use dirs::home_dir;
use nova_exec_server_utils_absolute_path::AbsolutePathBuf;
use std::path::PathBuf;

/// Returns the path to the Nova executor configuration directory, which can be
/// specified by the `NOVA_EXEC_SERVER_HOME` environment variable. If not set, defaults to
/// `~/.nova/exec-server`.
///
/// - If `NOVA_EXEC_SERVER_HOME` is set, the value must exist and be a directory. The
///   value will be canonicalized and this function will Err otherwise.
/// - If `NOVA_EXEC_SERVER_HOME` is not set, this function does not verify that the
///   directory exists.
pub fn find_nova_exec_server_home() -> std::io::Result<AbsolutePathBuf> {
    let nova_exec_server_home_env = std::env::var("NOVA_EXEC_SERVER_HOME")
        .ok()
        .filter(|val| !val.is_empty());
    find_nova_exec_server_home_from_env(nova_exec_server_home_env.as_deref())
}

/// 解析 executor home `config.toml` 顶层的 `allow_symlinked_nova_home` 宽松项。
///
/// 返回启用时允许的"起始 home"：优先保留 `NOVA_EXEC_SERVER_HOME` 配置的别名
/// 形式（canonical 目标必须等于实际 executor home），否则用 home 本体。
/// 配置缺失/未启用/解析失败一律返回 None（宽松项宁可不生效也不炸服务）。
///
/// 调用方负责平台门控（macOS Seatbelt 可写根软链检查是唯一消费方）。
/// CLI（exec-server-cli）与集成测试夹具（exec-server/tests/common）共用本函数，
/// 避免两处漂移（对位 codex `codex_config::allowed_symlinked_codex_home` 由
/// CLI 与测试二进制分派共用同一份逻辑）。
pub fn allowed_symlinked_nova_home_from_config() -> Option<AbsolutePathBuf> {
    let home = find_nova_exec_server_home().ok()?;
    let config_text = std::fs::read_to_string(home.join("config.toml")).ok()?;
    if !allow_symlinked_nova_home_enabled(&config_text) {
        return None;
    }

    // 保留 NOVA_EXEC_SERVER_HOME 配置的别名形式，但其规范化目标必须等于
    // 实际 executor home（对位 codex allowed_symlinked_codex_home）。
    let configured_alias = std::env::var_os("NOVA_EXEC_SERVER_HOME")
        .filter(|path| !path.is_empty())
        .and_then(|path| AbsolutePathBuf::from_absolute_path(path).ok())
        .filter(|path| path.canonicalize().ok().as_ref() == Some(&home));
    configured_alias.or(Some(home))
}

fn allow_symlinked_nova_home_enabled(config_text: &str) -> bool {
    config_text
        .parse::<toml::Table>()
        .ok()
        .and_then(|config| config.get("allow_symlinked_nova_home")?.as_bool())
        .unwrap_or(false)
}

fn find_nova_exec_server_home_from_env(
    nova_exec_server_home_env: Option<&str>,
) -> std::io::Result<AbsolutePathBuf> {
    // Honor the `NOVA_EXEC_SERVER_HOME` environment variable when it is set to allow users
    // (and tests) to override the default location.
    match nova_exec_server_home_env {
        Some(val) => {
            let path = PathBuf::from(val);
            let metadata = std::fs::metadata(&path).map_err(|err| match err.kind() {
                std::io::ErrorKind::NotFound => std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!(
                        "NOVA_EXEC_SERVER_HOME points to {val:?}, but that path does not exist"
                    ),
                ),
                _ => std::io::Error::new(
                    err.kind(),
                    format!("failed to read NOVA_EXEC_SERVER_HOME {val:?}: {err}"),
                ),
            })?;

            if !metadata.is_dir() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "NOVA_EXEC_SERVER_HOME points to {val:?}, but that path is not a directory"
                    ),
                ))
            } else {
                let canonical = path.canonicalize().map_err(|err| {
                    std::io::Error::new(
                        err.kind(),
                        format!("failed to canonicalize NOVA_EXEC_SERVER_HOME {val:?}: {err}"),
                    )
                })?;
                AbsolutePathBuf::from_absolute_path(canonical)
            }
        }
        None => {
            let mut p = home_dir().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Could not find home directory",
                )
            })?;
            p.push(".nova/exec-server");
            AbsolutePathBuf::from_absolute_path(p)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_nova_exec_server_home_from_env;
    use dirs::home_dir;
    use nova_exec_server_utils_absolute_path::AbsolutePathBuf;
    use pretty_assertions::assert_eq;
    use std::fs;
    use std::io::ErrorKind;
    use tempfile::TempDir;

    #[test]
    fn find_nova_exec_server_home_env_missing_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let missing = temp_home.path().join("missing-sandbox-home");
        let missing_str = missing
            .to_str()
            .expect("missing nova executor home path should be valid utf-8");

        let err = find_nova_exec_server_home_from_env(Some(missing_str))
            .expect_err("missing NOVA_EXEC_SERVER_HOME");
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(
            err.to_string().contains("NOVA_EXEC_SERVER_HOME"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_nova_exec_server_home_env_file_path_is_fatal() {
        let temp_home = TempDir::new().expect("temp home");
        let file_path = temp_home.path().join("sandbox-home.txt");
        fs::write(&file_path, "not a directory").expect("write temp file");
        let file_str = file_path
            .to_str()
            .expect("file nova executor home path should be valid utf-8");

        let err = find_nova_exec_server_home_from_env(Some(file_str))
            .expect_err("file NOVA_EXEC_SERVER_HOME");
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(
            err.to_string().contains("not a directory"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_nova_exec_server_home_env_valid_directory_canonicalizes() {
        let temp_home = TempDir::new().expect("temp home");
        let temp_str = temp_home
            .path()
            .to_str()
            .expect("temp nova executor home path should be valid utf-8");

        let resolved = find_nova_exec_server_home_from_env(Some(temp_str))
            .expect("valid NOVA_EXEC_SERVER_HOME");
        let expected = temp_home
            .path()
            .canonicalize()
            .expect("canonicalize temp home");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }

    #[test]
    fn find_nova_exec_server_home_without_env_uses_default_home_dir() {
        let resolved = find_nova_exec_server_home_from_env(/*nova_exec_server_home_env*/ None)
            .expect("default NOVA_EXEC_SERVER_HOME");
        let mut expected = home_dir().expect("home dir");
        expected.push(".nova/exec-server");
        let expected = AbsolutePathBuf::from_absolute_path(expected).expect("absolute home");
        assert_eq!(resolved, expected);
    }
}

#[cfg(test)]
mod symlink_opt_out_tests {
    use super::allow_symlinked_nova_home_enabled;

    // 对位原 exec-server-cli symlink_config_tests::parses_symlink_opt_out_flag：
    // 解析逻辑随 allowed_symlinked_nova_home_from_config 迁入本 crate，测试随之迁移。
    #[test]
    fn parses_symlink_opt_out_flag() {
        assert!(allow_symlinked_nova_home_enabled(
            "allow_symlinked_nova_home = true\n"
        ));
        assert!(!allow_symlinked_nova_home_enabled(
            "allow_symlinked_nova_home = false\n"
        ));
        assert!(!allow_symlinked_nova_home_enabled(
            "allow_symlinked_nova_home = \"yes\"\n"
        ));
        assert!(!allow_symlinked_nova_home_enabled("[otel]\n"));
        assert!(!allow_symlinked_nova_home_enabled("not valid toml"));
    }
}
