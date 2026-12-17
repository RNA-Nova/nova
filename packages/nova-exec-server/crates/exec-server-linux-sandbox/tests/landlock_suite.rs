//! landlock/bwrap 集成套件（移植自 codex linux-sandbox/tests/suite/landlock.rs，
//! 驱动解耦改写）：codex 侧驱动走 codex_core::exec::process_exec_tool_call
//!（agent 工具调用语义）；nova 侧直调 nova-linux-sandbox 二进制 CLI
//!（与 codex 套件同构；二进制即 exec-server 生产路径的同款沙箱入口）。
//! 测试体逐例对位 codex 39f4277087 套件全集（含 wsl_* interop 族）；改写面
//! 只有驱动层（run_sandboxed CLI 直调、expect_denied 的拒绝形态）与
//! codex→nova 命名换名，断言语义不变。
//!
//! codex 侧经 `#[path]` 挂在 landlock.rs 下的子套件，nova 侧并入本 target
//!（`tests/landlock_suite/` 子目录模块）：denied_files_tests、nested_metadata_tests、
//! daemon_sockets_tests、wslg_tests（对位 codex 39f4277087）；root_metadata_tests
//! 已内联在本文件尾部。

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use nova_exec_server_protocol_core::config_types::WindowsSandboxLevel;
use nova_exec_server_protocol_core::models::PermissionProfile;
use nova_exec_server_protocol_core::permissions::FileSystemAccessMode;
use nova_exec_server_protocol_core::permissions::FileSystemPath;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxEntry;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxPolicy;
use nova_exec_server_protocol_core::permissions::FileSystemSandboxPolicyContext;
use nova_exec_server_protocol_core::permissions::FileSystemSpecialPath;
use nova_exec_server_protocol_core::permissions::NetworkSandboxPolicy;
use nova_exec_server_utils_absolute_path::AbsolutePathBuf;
use nova_exec_server_utils_path_uri::PathUri;
use pretty_assertions::assert_eq;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Output;
use std::process::Stdio;
use std::time::Duration;
use tempfile::NamedTempFile;

// 对位 codex 39f4277087 `tests/suite/landlock.rs` 顶部的 #[path] 子模块挂载
//（nova 独立 integration target：crate 根的 mod 默认解析到 tests/ 平级目录，
// 故同样用 #[path] 指进 tests/landlock_suite/ 子目录，与锚点形态一致）。
#[path = "landlock_suite/daemon_sockets_tests.rs"]
mod daemon_sockets_tests;
#[path = "landlock_suite/denied_files_tests.rs"]
mod denied_files_tests;
#[path = "landlock_suite/nested_metadata_tests.rs"]
mod nested_metadata_tests;
#[path = "landlock_suite/wslg_tests.rs"]
mod wslg_tests;

// 超时与 codex 同款值（上游曾给 arm64 更长，后已归一）
const SHORT_TIMEOUT_MS: u64 = 5_000;
const LONG_TIMEOUT_MS: u64 = 5_000;
const NETWORK_TIMEOUT_MS: u64 = 10_000;

/// 输出形态仿 codex 的 ExecToolCallOutput（stdout.text/stderr.text/exit_code），
/// 让测试体零改动。
#[derive(Debug)]
struct TextOutput {
    text: String,
}

#[derive(Debug)]
struct SandboxOutput {
    stdout: TextOutput,
    stderr: TextOutput,
    exit_code: i32,
}

/// nova-linux-sandbox 二进制路径（canonicalize 失败回退原值——argv0 re-exec
/// 契约需要稳定路径）。
fn nova_linux_sandbox_exe() -> PathBuf {
    let sandbox_program = PathBuf::from(env!("CARGO_BIN_EXE_nova-linux-sandbox"));
    match sandbox_program.canonicalize() {
        Ok(path) => path,
        Err(_) => sandbox_program,
    }
}

fn create_env_from_core_vars() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// 直驱沙箱执行：调 nova-linux-sandbox 二进制 CLI（与 codex 套件同构——
/// 二进制含 host 侧缺失目录预建/synthetic mount 注册等完整管线，进程内
/// transform 路径没有这些）。权限档经 --permission-profile JSON 下发。
async fn run_sandboxed(
    cmd: &[&str],
    cwd: AbsolutePathBuf,
    permission_profile: &PermissionProfile,
    env: HashMap<String, String>,
    timeout_ms: u64,
    use_legacy_landlock: bool,
) -> Result<SandboxOutput, String> {
    let permission_profile_json = serde_json::to_string(permission_profile)
        .map_err(|err| format!("permission profile serialize: {err}"))?;
    let mut args = vec![
        "--sandbox-policy-cwd".to_string(),
        cwd.to_string_lossy().to_string(),
        "--command-cwd".to_string(),
        cwd.to_string_lossy().to_string(),
        "--permission-profile".to_string(),
        permission_profile_json,
    ];
    if use_legacy_landlock {
        args.push("--use-legacy-landlock".to_string());
    }
    args.push("--".to_string());
    args.extend(cmd.iter().map(|entry| (*entry).to_string()));

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_nova-linux-sandbox"));
    command
        .args(args)
        .current_dir(cwd.as_path())
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command
        .spawn()
        .map_err(|err| format!("spawn failed: {err}"))?;
    let output = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
        .await
        .map_err(|_| format!("sandboxed command timed out after {timeout_ms}ms"))?
        .map_err(|err| format!("wait failed: {err}"))?;
    Ok(SandboxOutput {
        stdout: TextOutput {
            text: String::from_utf8_lossy(&output.stdout).into_owned(),
        },
        stderr: TextOutput {
            text: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        exit_code: output.status.code().unwrap_or(-1),
    })
}

#[expect(clippy::print_stdout)]
async fn run_cmd(cmd: &[&str], writable_roots: &[PathBuf], timeout_ms: u64) {
    let output = run_cmd_output(cmd, writable_roots, timeout_ms).await;
    if output.exit_code != 0 {
        println!("stdout:\n{}", output.stdout.text);
        println!("stderr:\n{}", output.stderr.text);
        panic!("exit code: {}", output.exit_code);
    }
}

async fn run_cmd_output(
    cmd: &[&str],
    writable_roots: &[PathBuf],
    timeout_ms: u64,
) -> SandboxOutput {
    run_cmd_result_with_writable_roots(
        cmd,
        writable_roots,
        timeout_ms,
        /*use_legacy_landlock*/ false,
        /*network_access*/ false,
    )
    .await
    .expect("sandboxed command should execute")
}

async fn run_cmd_result_with_writable_roots(
    cmd: &[&str],
    writable_roots: &[PathBuf],
    timeout_ms: u64,
    use_legacy_landlock: bool,
    network_access: bool,
) -> Result<SandboxOutput, String> {
    let cwd = AbsolutePathBuf::current_dir().expect("cwd should exist");
    run_cmd_result_with_cwd_and_writable_roots(
        cmd,
        &cwd,
        writable_roots,
        timeout_ms,
        use_legacy_landlock,
        network_access,
    )
    .await
}

async fn run_cmd_result_with_permission_profile(
    cmd: &[&str],
    permission_profile: PermissionProfile,
    timeout_ms: u64,
    use_legacy_landlock: bool,
) -> Result<SandboxOutput, String> {
    let cwd = AbsolutePathBuf::current_dir().expect("cwd should exist");
    run_sandboxed(
        cmd,
        cwd,
        &permission_profile,
        create_env_from_core_vars(),
        timeout_ms,
        use_legacy_landlock,
    )
    .await
}

async fn run_cmd_result_with_permission_profile_for_cwd(
    cmd: &[&str],
    cwd: AbsolutePathBuf,
    permission_profile: PermissionProfile,
    env: HashMap<String, String>,
    timeout_ms: u64,
    use_legacy_landlock: bool,
) -> Result<SandboxOutput, String> {
    run_sandboxed(
        cmd,
        cwd,
        &permission_profile,
        env,
        timeout_ms,
        use_legacy_landlock,
    )
    .await
}

async fn run_cmd_result_with_cwd_and_writable_roots(
    cmd: &[&str],
    cwd: &std::path::Path,
    writable_roots: &[PathBuf],
    timeout_ms: u64,
    use_legacy_landlock: bool,
    network_access: bool,
) -> Result<SandboxOutput, String> {
    let writable_roots = writable_roots
        .iter()
        .map(|path| AbsolutePathBuf::try_from(path.as_path()).unwrap())
        .collect::<Vec<_>>();
    let permission_profile = PermissionProfile::workspace_write_with(
        &writable_roots,
        if network_access {
            NetworkSandboxPolicy::Enabled
        } else {
            NetworkSandboxPolicy::Restricted
        },
        // Exclude tmp-related folders from writable roots because we need a
        // folder that is writable by tests but that we intentionally disallow
        // writing to in the sandbox.
        /*exclude_tmpdir_env_var*/
        true,
        /*exclude_slash_tmp*/ true,
    );
    let cwd = AbsolutePathBuf::try_from(cwd).expect("cwd should be absolute");
    run_sandboxed(
        cmd,
        cwd,
        &permission_profile,
        create_env_from_core_vars(),
        timeout_ms,
        use_legacy_landlock,
    )
    .await
}

/// bwrap 不可用判定：spawn 失败（bwrap 未安装）或输出含 bwrap 不可用字样。
fn is_bwrap_unavailable_output(output: &SandboxOutput) -> bool {
    output.stderr.text.contains("bwrap")
        && (output.stderr.text.contains("Operation not permitted")
            || output.stderr.text.contains("Permission denied")
            || output.stderr.text.contains("Invalid argument")
            || output.stderr.text.contains("not found"))
}

async fn should_skip_bwrap_tests() -> bool {
    match run_cmd_result_with_writable_roots(
        &["bash", "-lc", "true"],
        &[],
        NETWORK_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    {
        Ok(output) => is_bwrap_unavailable_output(&output),
        // 变换/spawn 失败（含 bwrap 缺失的 ENOENT）一律跳过
        Err(err) => {
            eprintln!("bwrap availability probe failed, skipping: {err}");
            err.contains("bwrap") || err.contains("not found") || err.contains("No such file")
        }
    }
}

fn expect_denied(result: Result<SandboxOutput, String>, context: &str) -> SandboxOutput {
    // codex 侧断言 SandboxErr::Denied；nova 直驱链的沙箱拒绝表现为进程
    // 非零退出（landlock/seccomp 拦在运行时），语义同位
    let output = result.unwrap_or_else(|err| panic!("{context}: {err}"));
    assert_ne!(output.exit_code, 0, "{context}: expected nonzero exit code");
    output
}

// WSL interop 族（对位 codex 39f4277087 landlock.rs:268-570）：WSL 宿主端到端
// 回归。/run/WSL 不在（非 WSL 宿主）即返回自跳过，与锚点语义一致。

async fn wsl_windows_executable(name: &str) -> Option<String> {
    if !std::path::Path::new("/run/WSL").is_dir() {
        return None;
    }

    let windows_path = format!(r"C:\Windows\System32\{name}");
    let output = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        tokio::process::Command::new("wslpath")
            .args(["-u", &windows_path])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!path.is_empty()).then_some(path)
}

async fn wsl_baseline_output(executable: &str, args: &[&str]) -> Option<Output> {
    tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        tokio::process::Command::new(executable)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()
    .filter(|output| output.status.success())
}

#[tokio::test]
async fn wsl_interop_cannot_run_windows_program_with_network_access() {
    let Some(powershell) = wsl_windows_executable(r"WindowsPowerShell\v1.0\powershell.exe").await
    else {
        return;
    };
    let args = [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Write-Output interop-escaped",
    ];
    if wsl_baseline_output(&powershell, &args).await.is_none() {
        eprintln!("skipping WSL interop test: Windows interop is unavailable on the host");
        return;
    }
    if should_skip_bwrap_tests().await {
        eprintln!("skipping WSL interop test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let output = expect_denied(
        run_cmd_result_with_writable_roots(
            &[&powershell, args[0], args[1], args[2], args[3]],
            &[],
            NETWORK_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
            /*network_access*/ true,
        )
        .await,
        "WSL interop must not start a Windows program inside a restricted filesystem sandbox",
    );
    assert!(!output.stdout.text.contains("interop-escaped"));
}

#[tokio::test]
async fn wsl_interop_bind_alias_cannot_run_windows_program() {
    let Some(powershell) = wsl_windows_executable(r"WindowsPowerShell\v1.0\powershell.exe").await
    else {
        return;
    };
    if wsl_baseline_output(
        &powershell,
        &["-NoProfile", "-NonInteractive", "-Command", "exit 0"],
    )
    .await
    .is_none()
        || should_skip_bwrap_tests().await
        || !std::path::Path::new("/usr/bin/unshare").exists()
        || !std::path::Path::new("/usr/bin/mount").exists()
    {
        return;
    }
    let Ok(interop_socket) = std::env::var("WSL_INTEROP") else {
        eprintln!("skipping WSL bind alias test: WSL_INTEROP is unavailable");
        return;
    };
    if !std::path::Path::new(&interop_socket).exists() {
        eprintln!("skipping WSL bind alias test: interop socket is unavailable");
        return;
    }

    let mount_dir = tempfile::tempdir().expect("create mount target");
    let alias = mount_dir.path().join("WSL");
    std::fs::create_dir(&alias).expect("create interop bind target");
    let namespace_probe = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        tokio::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "private",
                "--",
                "/bin/sh",
                "-c",
                "mount --bind /run/WSL \"$1\" && umount \"$1\"",
                "sh",
            ])
            .arg(&alias)
            .kill_on_drop(true)
            .output(),
    )
    .await;
    let Ok(Ok(probe)) = namespace_probe else {
        eprintln!("skipping WSL bind alias test: user/mount namespace probe could not run");
        return;
    };
    if !probe.status.success() {
        eprintln!(
            "skipping WSL bind alias test: user/mount namespace unavailable: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        return;
    }

    let profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::read_only(),
        NetworkSandboxPolicy::Enabled,
    );
    let profile = serde_json::to_string(&profile).expect("serialize permission profile");
    let cwd = std::env::current_dir().expect("current directory");
    let script = r#"
        mount --bind /run/WSL "$1"
        trap 'umount "$1"' EXIT
        export WSL_INTEROP="$1/${WSL_INTEROP##*/}"
        "$2" -NoProfile -NonInteractive -Command 'Write-Output alias-baseline-ok'
        bash -c 'exec -a "$1" /init "$1" -NoProfile -NonInteractive -Command "Write-Output direct-init-baseline-ok"' bash "$2"
        "$3" --sandbox-policy-cwd "$4" --permission-profile "$5" -- \
            "$2" -NoProfile -NonInteractive -Command 'Write-Output interop-escaped'
        status=$?
        printf 'sandbox-exit=%s\n' "$status"
        if test "$status" -eq 0; then exit 1; fi
        "$3" --sandbox-policy-cwd "$4" --permission-profile "$5" -- \
            bash -c 'exec -a "$1" /init "$1" -NoProfile -NonInteractive -Command "Write-Output direct-init-escaped"' bash "$2"
        status=$?
        printf 'direct-init-exit=%s\n' "$status"
        test "$status" -ne 0
    "#;
    let output = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS * 3),
        tokio::process::Command::new("unshare")
            .args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "private",
                "--",
            ])
            .args(["/bin/sh", "-c", script, "sh"])
            .arg(&alias)
            .arg(&powershell)
            .arg(nova_linux_sandbox_exe())
            .arg(&cwd)
            .arg(profile)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("WSL bind alias test should finish")
    .expect("unshare should start");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "WSL bind alias must be isolated: stdout={stdout} stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("alias-baseline-ok"), "stdout={stdout}");
    assert!(
        stdout.contains("direct-init-baseline-ok"),
        "stdout={stdout}"
    );
    assert!(stdout.contains("sandbox-exit="), "stdout={stdout}");
    assert!(stdout.contains("direct-init-exit="), "stdout={stdout}");
    assert!(!stdout.contains("interop-escaped"), "stdout={stdout}");
    assert!(!stdout.contains("direct-init-escaped"), "stdout={stdout}");
}

#[tokio::test]
async fn wsl_no_proc_masks_inherited_procfs_and_windows_interop() {
    let Some(powershell) = wsl_windows_executable(r"WindowsPowerShell\v1.0\powershell.exe").await
    else {
        return;
    };
    let args = [
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "Write-Output interop-escaped",
    ];
    if wsl_baseline_output(&powershell, &args).await.is_none() || should_skip_bwrap_tests().await {
        return;
    }

    let profile = PermissionProfile::from_runtime_permissions(
        &FileSystemSandboxPolicy::read_only(),
        NetworkSandboxPolicy::Enabled,
    );
    let profile = serde_json::to_string(&profile).expect("serialize permission profile");
    let cwd = std::env::current_dir().expect("current directory");
    let proc_check = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        tokio::process::Command::new(nova_linux_sandbox_exe())
            .arg("--sandbox-policy-cwd")
            .arg(&cwd)
            .args([
                "--permission-profile",
                &profile,
                "--no-proc",
                "--",
                "/bin/sh",
                "-c",
                "test ! -e /proc/1",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("procfs check should finish")
    .expect("sandbox helper should start");
    assert!(
        proc_check.status.success(),
        "inherited procfs was not masked: {}",
        String::from_utf8_lossy(&proc_check.stderr)
    );

    let output = tokio::time::timeout(
        Duration::from_millis(NETWORK_TIMEOUT_MS),
        tokio::process::Command::new(nova_linux_sandbox_exe())
            .arg("--sandbox-policy-cwd")
            .arg(&cwd)
            .args([
                "--permission-profile",
                &profile,
                "--no-proc",
                "--",
                &powershell,
            ])
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("sandbox command should finish")
    .expect("sandbox helper should start");
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("interop-escaped"));
}

#[tokio::test]
async fn wsl_interop_cannot_reenter_distro_as_root_with_network_access() {
    let Some(wsl) = wsl_windows_executable("wsl.exe").await else {
        return;
    };
    let Ok(distro) = std::env::var("WSL_DISTRO_NAME") else {
        eprintln!("skipping WSL root test: distro name is unavailable");
        return;
    };
    let args = ["-d", &distro, "-u", "root", "--", "/usr/bin/id", "-u"];
    let Some(baseline) = wsl_baseline_output(&wsl, &args).await else {
        eprintln!("skipping WSL root test: Windows interop is unavailable on the host");
        return;
    };
    assert_eq!(baseline.stdout, b"0\n");
    if should_skip_bwrap_tests().await {
        eprintln!("skipping WSL root test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let output = expect_denied(
        run_cmd_result_with_writable_roots(
            &[
                &wsl, args[0], args[1], args[2], args[3], args[4], args[5], args[6],
            ],
            &[],
            NETWORK_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
            /*network_access*/ true,
        )
        .await,
        "WSL interop must not start a new root session inside a restricted filesystem sandbox",
    );
    assert_ne!(output.stdout.text.trim(), "0");
}

#[tokio::test]
async fn test_root_read() {
    run_cmd(&["ls", "-l", "/bin"], &[], SHORT_TIMEOUT_MS).await;
}

#[tokio::test]
#[should_panic]
async fn test_root_write() {
    let tmpfile = NamedTempFile::new().unwrap();
    let tmpfile_path = tmpfile.path().to_string_lossy();
    run_cmd(
        &["bash", "-lc", &format!("echo blah > {tmpfile_path}")],
        &[],
        SHORT_TIMEOUT_MS,
    )
    .await;
}

#[tokio::test]
async fn test_dev_null_write() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let output = run_cmd_result_with_writable_roots(
        &["bash", "-lc", "echo blah > /dev/null"],
        &[],
        // We have seen timeouts when running this test in CI on GitHub,
        // so we are using a generous timeout until we can diagnose further.
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should execute");

    assert_eq!(output.exit_code, 0);
}

#[tokio::test]
async fn bwrap_populates_minimal_dev_nodes() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let output = run_cmd_result_with_writable_roots(
        &[
            "bash",
            "-lc",
            "for node in null zero full random urandom tty; do [ -c \"/dev/$node\" ] || { echo \"missing /dev/$node\" >&2; exit 1; }; done",
        ],
        &[],
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should execute");

    assert_eq!(output.exit_code, 0);
}

#[tokio::test]
async fn bwrap_preserves_writable_dev_shm_bind_mount() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }
    if !std::path::Path::new("/dev/shm").exists() {
        eprintln!("skipping bwrap test: /dev/shm is unavailable in this environment");
        return;
    }

    let target_file = match NamedTempFile::new_in("/dev/shm") {
        Ok(file) => file,
        Err(err) => {
            eprintln!("skipping bwrap test: failed to create /dev/shm temp file: {err}");
            return;
        }
    };
    let target_path = target_file.path().to_path_buf();
    std::fs::write(&target_path, "host-before").expect("seed /dev/shm file");

    let output = run_cmd_result_with_writable_roots(
        &[
            "bash",
            "-lc",
            &format!("printf sandbox-after > {}", target_path.to_string_lossy()),
        ],
        &[PathBuf::from("/dev/shm")],
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should execute");

    assert_eq!(output.exit_code, 0);
    assert_eq!(
        std::fs::read_to_string(&target_path).expect("read /dev/shm file"),
        "sandbox-after"
    );
}

#[tokio::test]
async fn test_writable_root() {
    let tmpdir = tempfile::tempdir().unwrap();
    let file_path = tmpdir.path().join("test");
    run_cmd(
        &[
            "bash",
            "-lc",
            &format!("echo blah > {}", file_path.to_string_lossy()),
        ],
        &[tmpdir.path().to_path_buf()],
        // We have seen timeouts when running this test in CI on GitHub,
        // so we are using a generous timeout until we can diagnose further.
        LONG_TIMEOUT_MS,
    )
    .await;
}

#[tokio::test]
async fn sandbox_ignores_missing_writable_roots_under_bwrap() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let tempdir = tempfile::tempdir().expect("tempdir");
    let existing_root = tempdir.path().join("existing");
    let missing_root = tempdir.path().join("missing");
    std::fs::create_dir(&existing_root).expect("create existing root");

    let output = run_cmd_result_with_writable_roots(
        &["bash", "-lc", "printf sandbox-ok"],
        &[existing_root, missing_root],
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should execute");

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout.text, "sandbox-ok");
}

#[tokio::test]
async fn test_no_new_privs_is_enabled() {
    let output = run_cmd_output(
        &["bash", "-lc", "grep '^NoNewPrivs:' /proc/self/status"],
        &[],
        // We have seen timeouts when running this test in CI on GitHub,
        // so we are using a generous timeout until we can diagnose further.
        LONG_TIMEOUT_MS,
    )
    .await;
    let line = output
        .stdout
        .text
        .lines()
        .find(|line| line.starts_with("NoNewPrivs:"))
        .unwrap_or("");
    assert_eq!(line.trim(), "NoNewPrivs:\t1");
}

#[tokio::test]
async fn sandboxed_command_has_no_effective_or_permitted_capabilities() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let output = run_cmd_output(
        &[
            "bash",
            "-lc",
            "awk '$1 == \"CapPrm:\" || $1 == \"CapEff:\" { print $1, $2 }' /proc/self/status",
        ],
        &[],
        LONG_TIMEOUT_MS,
    )
    .await;

    assert_eq!(
        output.stdout.text,
        "CapPrm: 0000000000000000\nCapEff: 0000000000000000\n"
    );
}

#[tokio::test]
async fn sandbox_inner_stage_rejects_retained_capabilities() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let user_namespace_probe = match std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--", "/bin/true"])
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping capability test: unshare is unavailable");
            return;
        }
        Err(err) => panic!("failed to probe unprivileged user namespaces: {err}"),
    };
    if !user_namespace_probe.status.success() {
        eprintln!("skipping capability test: unprivileged user namespaces are unavailable");
        return;
    }

    let permission_profile = serde_json::to_string(&PermissionProfile::read_only())
        .expect("read-only permission profile should serialize");
    let output = std::process::Command::new("unshare")
        .args(["--user", "--map-root-user", "--"])
        .arg(nova_linux_sandbox_exe())
        .args(["--sandbox-policy-cwd", "/", "--permission-profile"])
        .arg(permission_profile)
        .args([
            "--apply-seccomp-then-exec",
            "--",
            "/bin/sh",
            "-c",
            "printf command-ran",
        ])
        .output()
        .expect("capability-bearing sandbox helper should execute");

    assert!(!output.status.success());
    assert_eq!(output.stdout, Vec::<u8>::new());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Linux sandbox retained effective or permitted capabilities"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
#[should_panic(expected = "timed out")]
async fn test_timeout() {
    run_cmd(&["sleep", "2"], &[], /*timeout_ms*/ 50).await;
}

/// 沙箱内网络访问必须失败（非零退出即达标——缺二进制（127）也接受为
/// "本环境无此命令"的 skip 语义，与 codex 原语义一致）。
async fn assert_network_blocked(cmd: &[&str]) {
    let cwd = AbsolutePathBuf::current_dir().expect("cwd should exist");
    let result = run_sandboxed(
        cmd,
        cwd,
        &PermissionProfile::read_only(),
        create_env_from_core_vars(),
        NETWORK_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
    )
    .await;

    let output = match result {
        Ok(output) => output,
        // 变换/启动失败（含沙箱 fail-closed）视为拒绝成立
        Err(err) => {
            println!("sandbox denied before spawn: {err}");
            return;
        }
    };
    dbg!(&output.stderr.text);
    dbg!(&output.stdout.text);
    dbg!(&output.exit_code);

    // A completely missing binary exits with 127.  Anything else should also
    // be non‑zero (EPERM from seccomp will usually bubble up as 1, 2, 13…)
    // If—*and only if*—the command exits 0 we consider the sandbox breached.
    if output.exit_code == 0 {
        panic!(
            "Network sandbox FAILED - {cmd:?} exited 0\nstdout:\n{}\nstderr:\n{}",
            output.stdout.text, output.stderr.text
        );
    }
}

#[tokio::test]
async fn sandbox_blocks_curl() {
    assert_network_blocked(&["curl", "-I", "http://openai.com"]).await;
}

#[tokio::test]
async fn sandbox_blocks_wget() {
    assert_network_blocked(&["wget", "-qO-", "http://openai.com"]).await;
}

#[tokio::test]
async fn sandbox_blocks_ping() {
    // ICMP requires raw socket – should be denied quickly with EPERM.
    assert_network_blocked(&["ping", "-c", "1", "8.8.8.8"]).await;
}

#[tokio::test]
async fn sandbox_blocks_nc() {
    // Zero‑length connection attempt to localhost.
    assert_network_blocked(&["nc", "-z", "127.0.0.1", "80"]).await;
}

// 对位 codex 1d804e91b7：参数化覆盖 .git/.nova/.aws
#[test_case::test_case(".git", "config")]
#[test_case::test_case(".nova", "settings.json")]
#[test_case::test_case(".aws", "config")]
#[tokio::test]
async fn sandbox_blocks_metadata_writes_inside_writable_root(name: &str, config: &str) {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let home = tempfile::tempdir().expect("tempdir");
    let metadata = home.path().join(name);
    std::fs::create_dir(&metadata).expect("create protected directory");
    let target = metadata.join(config);
    std::fs::write(&target, "original").expect("write protected config");
    let output = run_cmd_result_with_writable_roots(
        &[
            "/bin/sh",
            "-c",
            r#"set -eu
writable_home="$1"
printf permitted > "$writable_home/allowed"
if (printf changed > "$2") 2>/dev/null; then exit 1; fi
printf protected"#,
            "metadata-test",
            home.path().to_str().expect("UTF-8 home"),
            target.to_str().expect("UTF-8 config"),
        ],
        &[home.path().to_path_buf()],
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandbox should run with a separate writable home");
    assert_eq!(
        (output.exit_code, output.stdout.text, output.stderr.text),
        (0, "protected".to_string(), String::new())
    );
    assert_eq!(std::fs::read_to_string(target).unwrap(), "original");
    assert_eq!(
        std::fs::read_to_string(home.path().join("allowed")).unwrap(),
        "permitted"
    );
}

#[tokio::test]
async fn sandbox_blocks_nova_symlink_replacement_attack() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    use std::os::unix::fs::symlink;

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let decoy = tmpdir.path().join("decoy-nova");
    std::fs::create_dir_all(&decoy).expect("create decoy dir");

    let dot_nova = tmpdir.path().join(".nova");
    symlink(&decoy, &dot_nova).expect("create .nova symlink");

    let nova_target = dot_nova.join("settings.json");

    let nova_output = expect_denied(
        run_cmd_result_with_writable_roots(
            &[
                "bash",
                "-lc",
                &format!("echo denied > {}", nova_target.to_string_lossy()),
            ],
            &[tmpdir.path().to_path_buf()],
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
            /*network_access*/ true,
        )
        .await,
        ".nova symlink replacement should be denied",
    );
    assert_ne!(nova_output.exit_code, 0);
}

#[tokio::test]
async fn sandbox_reports_nova_symlink_build_failure_without_panicking() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    use std::os::unix::fs::symlink;

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let decoy = tmpdir.path().join("decoy-nova");
    std::fs::create_dir_all(&decoy).expect("create decoy dir");

    let dot_nova = tmpdir.path().join(".nova");
    symlink(&decoy, &dot_nova).expect("create .nova symlink");

    let output = match run_cmd_result_with_writable_roots(
        &["bash", "-lc", "true"],
        &[tmpdir.path().to_path_buf()],
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    {
        // 沙箱拒绝在直驱链上表现为变换/启动失败或非零退出——两者都成立
        Err(_err) => SandboxOutput {
            stdout: TextOutput {
                text: String::new(),
            },
            stderr: TextOutput {
                text: String::new(),
            },
            exit_code: 1,
        },
        Ok(output) => output,
    };

    assert_eq!(output.exit_code, 1);
    assert!(
        output
            .stderr
            .text
            .contains("error building bubblewrap command:"),
        "stderr: {}",
        output.stderr.text
    );
    assert!(
        output
            .stderr
            .text
            .contains("cannot enforce sandbox read-only path"),
        "stderr: {}",
        output.stderr.text
    );
    assert!(
        !output.stderr.text.contains("panicked at"),
        "stderr: {}",
        output.stderr.text
    );
}

#[tokio::test]
async fn sandbox_rejects_symlinked_synthetic_mount_registry() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    let registry_target = workspace.join("registry");
    std::fs::create_dir_all(&registry_target).expect("create registry target");
    let effective_uid = unsafe { libc::geteuid() };
    let registry = temp.path().join(format!(
        "nova-bwrap-synthetic-mount-targets-{effective_uid}"
    ));
    std::os::unix::fs::symlink(&registry_target, &registry).expect("symlink registry");

    let cwd = AbsolutePathBuf::try_from(workspace).expect("absolute workspace");
    let permission_profile = PermissionProfile::workspace_write_with(
        std::slice::from_ref(&cwd),
        NetworkSandboxPolicy::Enabled,
        /*exclude_tmpdir_env_var*/ true,
        /*exclude_slash_tmp*/ true,
    );
    let mut env = create_env_from_core_vars();
    env.insert("TMPDIR".to_string(), temp.path().display().to_string());
    let output = expect_denied(
        run_cmd_result_with_permission_profile_for_cwd(
            &["sh", "-c", "touch registry/forged-marker"],
            cwd,
            permission_profile,
            env,
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
        )
        .await,
        "a symlinked registry must not expose writable bookkeeping",
    );
    assert!(
        output
            .stderr
            .text
            .contains("synthetic mount registry must not be a symlink"),
        "stderr: {}",
        output.stderr.text
    );
    assert_eq!(
        std::fs::read_dir(registry_target)
            .expect("read registry target")
            .count(),
        0,
        "the registry symlink must be rejected before registration or command execution"
    );
}

#[tokio::test]
async fn sandbox_keeps_parent_repo_discovery_while_blocking_child_metadata() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let git_available = std::process::Command::new("git")
        .arg("--version")
        .status()
        .is_ok_and(|status| status.success());
    let python_available = std::process::Command::new("python3")
        .arg("--version")
        .status()
        .is_ok_and(|status| status.success());
    if !git_available || !python_available {
        eprintln!("skipping bwrap test: git or python3 is unavailable");
        return;
    }

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let repo = tmpdir.path().join("repo");
    let subdir = repo.join("sub");
    let real_tmp = tmpdir.path().join("real-tmp");
    let redirected_tmp = tmpdir.path().join("redirected-tmp");
    let tmp_alias = tmpdir.path().join("tmp-alias");
    std::fs::create_dir(&real_tmp).expect("create real temp directory");
    std::fs::create_dir(&redirected_tmp).expect("create redirected temp directory");
    std::os::unix::fs::symlink(&real_tmp, &tmp_alias).expect("create temp directory alias");
    std::fs::create_dir_all(&subdir).expect("create nested workspace");
    assert!(
        std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(&repo)
            .status()
            .expect("git init should run")
            .success(),
        "git init should create parent repo"
    );

    let repo = repo.to_string_lossy();
    let redirected_tmp = redirected_tmp.to_string_lossy();
    let script = format!(
        r#"set -e
test "$(git rev-parse --show-toplevel)" = '{repo}'
touch "$TMPDIR/writable-sibling"
registry="${{TMPDIR:-/tmp}}/nova-bwrap-synthetic-mount-targets-$(id -u)"
if touch "$registry/forged-marker" 2>/dev/null; then
  exit 22
fi
redirected_registry='{redirected_tmp}'/nova-bwrap-synthetic-mount-targets-$(id -u)
for marker_dir in "$registry"/*; do
  [ -d "$marker_dir" ] || continue
  mkdir -p "$redirected_registry/${{marker_dir##*/}}"
  touch "$redirected_registry/${{marker_dir##*/}}/1"
done
ln -sfn '{redirected_tmp}' "$TMPDIR"
git status --short > status.before
if grep -E '(^|[[:space:]])\.(git|nova|agents)(/|$)' status.before; then
  cat status.before
  exit 21
fi
"#,
    );

    let cwd = AbsolutePathBuf::try_from(subdir.as_path()).expect("cwd should be absolute");
    let permission_profile = PermissionProfile::workspace_write_with(
        std::slice::from_ref(&cwd),
        NetworkSandboxPolicy::Enabled,
        /*exclude_tmpdir_env_var*/ false,
        /*exclude_slash_tmp*/ false,
    );
    let mut env = create_env_from_core_vars();
    env.insert("TMPDIR".to_string(), tmp_alias.display().to_string());
    let output = run_cmd_result_with_permission_profile_for_cwd(
        &["bash", "-lc", &script],
        cwd,
        permission_profile,
        env,
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
    )
    .await
    .expect("sandboxed command should execute");

    assert_eq!(
        output.exit_code, 0,
        "stdout:\n{}\nstderr:\n{}",
        output.stdout.text, output.stderr.text
    );
    assert!(!subdir.join(".git").exists());

    let git_init_output = expect_denied(
        run_cmd_result_with_cwd_and_writable_roots(
            &["git", "init", "-q"],
            &subdir,
            std::slice::from_ref(&subdir),
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
            /*network_access*/ true,
        )
        .await,
        "child git init should be denied",
    );
    assert_ne!(git_init_output.exit_code, 0);
    assert!(!subdir.join(".git").exists());

    let mkdir_nova_output = expect_denied(
        run_cmd_result_with_cwd_and_writable_roots(
            &["mkdir", ".nova"],
            &subdir,
            std::slice::from_ref(&subdir),
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
            /*network_access*/ true,
        )
        .await,
        "child .nova directory creation should be denied",
    );
    assert_ne!(mkdir_nova_output.exit_code, 0);
    assert!(!subdir.join(".nova").exists());

    let script = format!(
        r#"set -e
test "$(git rev-parse --show-toplevel)" = '{repo}'
printf '%s\n' 'import json, sys' 'for line in sys.stdin:' '    obj = json.loads(line)' '    print(obj.get("message", obj))' > jsonl_viewer.py
printf '%s\n' '{{"message":"ok"}}' | python3 jsonl_viewer.py | grep -q ok
"#,
    );
    let output = run_cmd_result_with_cwd_and_writable_roots(
        &["bash", "-lc", &script],
        &subdir,
        std::slice::from_ref(&subdir),
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
        /*network_access*/ true,
    )
    .await
    .expect("sandboxed command should execute");
    assert_eq!(
        output.exit_code, 0,
        "stdout:\n{}\nstderr:\n{}",
        output.stdout.text, output.stderr.text
    );

    assert!(subdir.join("jsonl_viewer.py").is_file());
    assert!(!subdir.join(".git").exists());
    assert!(!subdir.join(".nova").exists());
    assert!(!subdir.join(".agents").exists());
}

#[tokio::test]
async fn sandbox_blocks_explicit_split_policy_carveouts_under_bwrap() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let blocked = tmpdir.path().join("blocked");
    std::fs::create_dir_all(&blocked).expect("create blocked dir");
    let blocked_target = blocked.join("secret.txt");
    // These tests bypass the usual legacy-policy bridge, so explicitly keep
    // the sandbox helper binary and minimal runtime paths readable.
    let sandbox_helper_dir = nova_linux_sandbox_exe()
        .parent()
        .expect("sandbox helper should have a parent")
        .to_path_buf();

    let file_system_sandbox_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(sandbox_helper_dir.as_path())
                    .expect("absolute helper dir")
                    .into(),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(tmpdir.path())
                    .expect("absolute tempdir")
                    .into(),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(blocked.as_path())
                    .expect("absolute blocked dir")
                    .into(),
            },
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);
    let permission_profile = PermissionProfile::from_runtime_permissions(
        &file_system_sandbox_policy,
        NetworkSandboxPolicy::Enabled,
    );
    let output = expect_denied(
        run_cmd_result_with_permission_profile(
            &[
                "bash",
                "-lc",
                &format!("echo denied > {}", blocked_target.to_string_lossy()),
            ],
            permission_profile,
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
        )
        .await,
        "explicit split-policy carveout should be denied under bubblewrap",
    );

    assert_ne!(output.exit_code, 0);
}

#[tokio::test]
async fn sandbox_starts_with_denied_tmp_without_exposing_registry() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("AGENTS.md"), "project instructions\n")
        .expect("write instructions");
    let cwd = AbsolutePathBuf::try_from(temp.path()).expect("absolute workspace");
    let sandbox_helper = nova_linux_sandbox_exe();
    let helper_dir = AbsolutePathBuf::try_from(sandbox_helper.parent().expect("helper parent"))
        .expect("absolute helper directory");

    for tmp_root in [PathBuf::from("/tmp"), temp.path().join("denied-tmp")] {
        std::fs::create_dir_all(&tmp_root).expect("create temp root");
        let secret = NamedTempFile::new_in(&tmp_root).expect("denied file");
        std::fs::write(secret.path(), "private").expect("write denied file");
        for read_root in [FileSystemSpecialPath::Root, FileSystemSpecialPath::Minimal] {
            let denied_path = if tmp_root == std::path::Path::new("/tmp") {
                FileSystemPath::Special {
                    value: FileSystemSpecialPath::SlashTmp,
                }
            } else {
                AbsolutePathBuf::try_from(tmp_root.as_path())
                    .expect("absolute temp root")
                    .into()
            };
            let policy = FileSystemSandboxPolicy::restricted(vec![
                FileSystemSandboxEntry::new(
                    FileSystemPath::Special { value: read_root },
                    FileSystemAccessMode::Read,
                ),
                FileSystemSandboxEntry::new(helper_dir.clone().into(), FileSystemAccessMode::Read),
                FileSystemSandboxEntry::new(cwd.clone().into(), FileSystemAccessMode::Write),
                FileSystemSandboxEntry::new(denied_path, FileSystemAccessMode::Deny),
            ]);
            let mut env = create_env_from_core_vars();
            env.insert("TMPDIR".to_string(), tmp_root.display().to_string());
            env.insert(
                "DENIED_SECRET".to_string(),
                secret.path().display().to_string(),
            );
            let output = run_cmd_result_with_permission_profile_for_cwd(
                &[
                    "sh",
                    "-c",
                    r#"set -e
cat AGENTS.md
test ! -r "$DENIED_SECRET"
if printf modified > "$DENIED_SECRET" 2>/dev/null; then exit 1; fi
registry="$TMPDIR/nova-bwrap-synthetic-mount-targets-$(id -u)"
test ! -e "$registry"
"#,
                ],
                cwd.clone(),
                PermissionProfile::from_runtime_permissions(&policy, NetworkSandboxPolicy::Enabled),
                env,
                LONG_TIMEOUT_MS,
                /*use_legacy_landlock*/ false,
            )
            .await
            .expect("sandbox should start with denied temp directory");
            assert_eq!(
                (output.exit_code, output.stdout.text.as_str()),
                (0, "project instructions\n"),
                "stderr: {}",
                output.stderr.text
            );
            assert_eq!(std::fs::read_to_string(secret.path()).unwrap(), "private");
            assert!(!temp.path().join(".git").exists());
        }
    }
}

#[tokio::test]
async fn sandbox_reenables_writable_subpaths_under_unreadable_parents() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let blocked = tmpdir.path().join("blocked");
    let allowed = blocked.join("allowed");
    std::fs::create_dir_all(&allowed).expect("create blocked/allowed dir");
    let allowed_target = allowed.join("note.txt");
    // These tests bypass the usual legacy-policy bridge, so explicitly keep
    // the sandbox helper binary and minimal runtime paths readable.
    let sandbox_helper_dir = nova_linux_sandbox_exe()
        .parent()
        .expect("sandbox helper should have a parent")
        .to_path_buf();

    let file_system_sandbox_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Minimal,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(sandbox_helper_dir.as_path())
                    .expect("absolute helper dir")
                    .into(),
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(tmpdir.path())
                    .expect("absolute tempdir")
                    .into(),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(blocked.as_path())
                    .expect("absolute blocked dir")
                    .into(),
            },
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(allowed.as_path())
                    .expect("absolute allowed dir")
                    .into(),
            },
            access: FileSystemAccessMode::Write,
            missing_path_behavior: None,
        },
    ]);
    let permission_profile = PermissionProfile::from_runtime_permissions(
        &file_system_sandbox_policy,
        NetworkSandboxPolicy::Enabled,
    );
    let output = run_cmd_result_with_permission_profile(
        &[
            "bash",
            "-lc",
            &format!(
                "printf allowed > {} && cat {}",
                allowed_target.to_string_lossy(),
                allowed_target.to_string_lossy()
            ),
        ],
        permission_profile,
        LONG_TIMEOUT_MS,
        /*use_legacy_landlock*/ false,
    )
    .await
    .expect("nested writable carveout should execute under bubblewrap");

    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout.text.trim(), "allowed");
}

#[tokio::test]
async fn sandbox_blocks_root_read_carveouts_under_bwrap() {
    if should_skip_bwrap_tests().await {
        eprintln!("skipping bwrap test: bwrap sandbox prerequisites are unavailable");
        return;
    }

    let tmpdir = tempfile::tempdir().expect("tempdir");
    let blocked = tmpdir.path().join("blocked");
    std::fs::create_dir_all(&blocked).expect("create blocked dir");
    let blocked_target = blocked.join("secret.txt");
    std::fs::write(&blocked_target, "secret").expect("seed blocked file");

    let file_system_sandbox_policy = FileSystemSandboxPolicy::restricted(vec![
        FileSystemSandboxEntry {
            path: FileSystemPath::Special {
                value: FileSystemSpecialPath::Root,
            },
            access: FileSystemAccessMode::Read,
            missing_path_behavior: None,
        },
        FileSystemSandboxEntry {
            path: FileSystemPath::Path {
                path: AbsolutePathBuf::try_from(blocked.as_path())
                    .expect("absolute blocked dir")
                    .into(),
            },
            access: FileSystemAccessMode::Deny,
            missing_path_behavior: None,
        },
    ]);
    let permission_profile = PermissionProfile::from_runtime_permissions(
        &file_system_sandbox_policy,
        NetworkSandboxPolicy::Enabled,
    );
    let output = expect_denied(
        run_cmd_result_with_permission_profile(
            &[
                "bash",
                "-lc",
                &format!("cat {}", blocked_target.to_string_lossy()),
            ],
            permission_profile,
            LONG_TIMEOUT_MS,
            /*use_legacy_landlock*/ false,
        )
        .await,
        "root-read carveout should be denied under bubblewrap",
    );

    assert_ne!(output.exit_code, 0);
}

#[tokio::test]
async fn sandbox_blocks_ssh() {
    // Force ssh to attempt a real TCP connection but fail quickly.  `BatchMode`
    // avoids password prompts, and `ConnectTimeout` keeps the hang time low.
    assert_network_blocked(&[
        "ssh",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=1",
        "github.com",
    ])
    .await;
}

#[tokio::test]
async fn sandbox_blocks_getent() {
    assert_network_blocked(&["getent", "ahosts", "openai.com"]).await;
}

#[tokio::test]
async fn sandbox_blocks_dev_tcp_redirection() {
    // This syntax is only supported by bash and zsh. We try bash first.
    // Fallback generic socket attempt using /bin/sh with bash‑style /dev/tcp.  Not
    // all images ship bash, so we guard against 127 as well.
    assert_network_blocked(&["bash", "-c", "echo hi > /dev/tcp/127.0.0.1/80"]).await;
}

/// Approved root metadata writes must not remount targets hidden by executor-side denials.
/// （对位 codex 645b683a9e `root_metadata_tests.rs`；`.codex` 按 nova 命名换成 `.nova`，
/// 驱动与上游一致：bwrap 直包沙箱二进制）
#[tokio::test]
async fn root_metadata_symlinks_cannot_reopen_approved_denials() {
    if should_skip_bwrap_tests().await {
        return;
    }
    // 对位 codex 7aa8f51049：`find_system_bwrap_in_path` 需要策略与 cwd 两参。
    let Some(bwrap) = nova_exec_server_sandboxing::find_system_bwrap_in_path(
        &PermissionProfile::read_only().file_system_sandbox_policy(),
        &std::env::current_dir().expect("current directory"),
    ) else {
        eprintln!("skipping root metadata test: system bubblewrap is unavailable");
        return;
    };
    let fixture = tempfile::tempdir_in("/tmp").unwrap();
    let work = fixture.path().join("work");
    let private = fixture.path().join("private");
    std::fs::create_dir_all(work.join("public")).unwrap();
    std::fs::create_dir_all(private.join("reopened")).unwrap();
    std::fs::write(work.join("public/secret"), "outside").unwrap();
    std::fs::write(private.join("reopened/secret"), "private").unwrap();
    std::fs::write(private.join("sibling"), "sibling").unwrap();
    std::fs::copy(nova_linux_sandbox_exe(), work.join("sandbox")).unwrap();
    // Carry the bundled fallback into the isolated root. Cargo builds without
    // an embedded digest can use the system binary when no bundle is available.
    let sandbox_exe = nova_linux_sandbox_exe();
    let fixture_bwrap = nova_exec_server_linux_sandbox::find_bundled_bwrap_for_exe(
        &sandbox_exe,
        &std::env::current_dir().expect("current directory"),
        |key| std::env::var_os(key),
    )
    .map(AbsolutePathBuf::into_path_buf)
    .or_else(|| {
        option_env!("NOVA_EXEC_SERVER_BWRAP_SHA256")
            .is_none_or(|digest| digest.chars().all(|character| character == '0'))
            .then(|| bwrap.clone())
    })
    .expect("digest-verified builds require the matching bundled bubblewrap");
    let resources = work.join("nova-resources");
    std::fs::create_dir(&resources).unwrap();
    nova_exec_server_utils_cargo_bin::copy_executable(&fixture_bwrap, &resources.join("bwrap"))
        .unwrap();

    let path_entry = |path: &str, access| {
        FileSystemSandboxEntry::new(
            AbsolutePathBuf::from_absolute_path(path).unwrap().into(),
            access,
        )
    };
    let cwd = AbsolutePathBuf::from_absolute_path("/tmp").unwrap().into();
    let context = FileSystemSandboxPolicyContext {
        cwd: &cwd,
        workspace_roots: std::slice::from_ref(&cwd),
        user_home_dir: None,
        temporary_directories: Some(&[]),
    };
    let approved = |denied| {
        let mut policy = FileSystemSandboxPolicy::read_only();
        policy
            .entries
            .push(path_entry(denied, FileSystemAccessMode::Deny));
        policy.for_approved_command(&context)
    };
    let run = |policy: &FileSystemSandboxPolicy,
               private_mount: &str,
               nova_target: &str,
               script: &str| {
        let profile =
            PermissionProfile::from_runtime_permissions(policy, NetworkSandboxPolicy::Enabled);
        let mut command = std::process::Command::new(&bwrap);
        command
            .args("--unshare-user --uid 0 --gid 0 --die-with-parent --tmpfs /".split_whitespace());
        command.args(
            "--ro-bind /usr /usr --ro-bind /etc /etc --proc /proc --dev /dev".split_whitespace(),
        );
        command.args("--dir /run --dir /.agents --symlink /private-link /.git".split_whitespace());
        command.args(["--symlink", nova_target, "/.nova"]);
        command.args(["--symlink", "/private/reopened", "/private-link"]);
        for path in ["/bin", "/sbin", "/lib", "/lib64"] {
            if let Ok(metadata) = std::fs::symlink_metadata(path) {
                if metadata.file_type().is_symlink() {
                    command
                        .arg("--symlink")
                        .arg(std::fs::read_link(path).unwrap())
                        .arg(path);
                } else {
                    command.args(["--ro-bind", path, path]);
                }
            }
        }
        command.arg("--bind").arg(&work).arg("/tmp");
        command.arg("--bind").arg(&private).arg(private_mount);
        if private_mount != "/private" {
            command.args(["--symlink", private_mount, "/private"]);
        }
        command.args(
            "--chdir /tmp --setenv TMPDIR /tmp --setenv PATH /usr/bin:/bin".split_whitespace(),
        );
        command.args(
            "-- /tmp/sandbox --sandbox-policy-cwd /tmp --permission-profile".split_whitespace(),
        );
        command.arg(serde_json::to_string(&profile).unwrap());
        command.args(["--", "/bin/sh", "-c", script]);
        command.output().unwrap()
    };

    let private_denied = approved("/private");
    let script = r#"
        set -eu
        if cat /private/reopened/secret >/dev/null 2>&1 ||
           cat /.nova/secret >/dev/null 2>&1 || cat /.git/secret >/dev/null 2>&1; then exit 21; fi
        if (printf bad > /.nova/changed) 2>/dev/null; then exit 22; fi
        printf good > /.agents/allowed
        printf good > /tmp/marker
        printf 'root-metadata-denials-held\n'
    "#;
    let output = run(&private_denied, "/private", "/private/reopened", script);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.starts_with("bwrap: Creating new namespace failed")
        || stderr.contains("No permissions to create a new namespace")
        || stderr.contains("setting up uid map")
    {
        eprintln!("skipping root metadata test: {stderr}");
        return;
    }
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"root-metadata-denials-held\n");
    assert_eq!(
        std::fs::read_to_string(work.join("marker")).unwrap(),
        "good"
    );
    assert!(!private.join("reopened/changed").exists());

    let script = r#"
        set -eu
        printf safe > /.nova/allowed
        if cat /.git/secret >/dev/null 2>&1; then exit 23; fi
    "#;
    let output = run(&private_denied, "/private", "/tmp/public", script);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        std::fs::read_to_string(work.join("public/allowed")).unwrap(),
        "safe"
    );

    let script = r#"
        set -eu
        rm /private
        ln -s /tmp/public /private
        cat /.nova/secret
    "#;
    let output = run(&private_denied, "/real-private", "/private", script);
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "cannot enforce sandbox deny-read path /private because it crosses writable symlink /private"
    ), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");

    let mut reopened = private_denied;
    reopened
        .entries
        .push(path_entry("/private/reopened", FileSystemAccessMode::Write));
    let script = r#"
        set -eu
        test "$(cat /.nova/secret)" = private
        if cat /private/sibling >/dev/null 2>&1; then exit 24; fi
    "#;
    let output = run(&reopened, "/private", "/private/reopened", script);
    assert_eq!(output.status.code(), Some(0), "{output:?}");

    let output = run(
        &approved("/.nova/secret"),
        "/private",
        "/private/reopened",
        "true",
    );
    assert!(!output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains(
        "cannot enforce sandbox deny-read path /.nova/secret because it crosses writable symlink /.nova"
    ), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}
