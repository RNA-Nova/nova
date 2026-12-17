//! 识别 Exec 节点的安装包布局。
//!
//! 开发构建没有 `nova-package.json` 时按无安装布局处理；一旦存在 manifest，
//! 其内容必须完整且与当前可执行文件一致，避免错误目录进入 PATH。

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use nova_exec_server_utils_path_uri::PathUri;
use serde::Deserialize;

const PACKAGE_METADATA_FILENAME: &str = "nova-package.json";
const BIN_DIRNAME: &str = "bin";
const RESOURCES_DIRNAME: &str = "nova-resources";
const PATH_DIRNAME: &str = "nova-path";
const LAYOUT_VERSION: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageLayout {
    #[allow(dead_code)] // 后续 helper 定位复用同一安装布局
    pub(crate) package_dir: PathBuf,
    #[allow(dead_code)]
    pub(crate) resources_dir: PathBuf,
    pub(crate) path_dir: Option<PathBuf>,
    /// 安装包发布版本（manifest version 字段）——对位上游 build-info 的
    /// packaged version；release_version 据此上报，开发构建（无 manifest）
    /// 回退 "0.0.0"。
    #[allow(dead_code)]
    pub(crate) version: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageMetadata {
    layout_version: u64,
    version: String,
    target: String,
    entrypoint: String,
    resources_dir: String,
    path_dir: String,
}

#[derive(Debug)]
pub(crate) struct InstallContext {
    pub(crate) package_layout: Option<PackageLayout>,
}

impl InstallContext {
    pub(crate) fn current() -> io::Result<Self> {
        Self::from_exe(&std::env::current_exe()?)
    }

    pub(crate) fn from_exe(exe_path: &Path) -> io::Result<Self> {
        let canonical_exe = std::fs::canonicalize(exe_path)?;
        let Some(exe_dir) = canonical_exe.parent() else {
            return Ok(Self {
                package_layout: None,
            });
        };
        if exe_dir.file_name() != Some(OsStr::new(BIN_DIRNAME)) {
            return Ok(Self {
                package_layout: None,
            });
        }
        let Some(package_dir) = exe_dir.parent() else {
            return Ok(Self {
                package_layout: None,
            });
        };
        let metadata_path = package_dir.join(PACKAGE_METADATA_FILENAME);
        if !metadata_path.is_file() {
            return Ok(Self {
                package_layout: None,
            });
        }

        let metadata: PackageMetadata = serde_json::from_slice(&std::fs::read(&metadata_path)?)
            .map_err(|error| invalid_layout(&metadata_path, error))?;
        let executable_name = canonical_exe.file_name().ok_or_else(|| {
            invalid_layout(
                &metadata_path,
                "current executable has no file name".to_string(),
            )
        })?;
        let expected_entrypoint = format!("{BIN_DIRNAME}/{}", executable_name.to_string_lossy());
        if metadata.layout_version != LAYOUT_VERSION {
            return Err(invalid_layout(
                &metadata_path,
                format!("unsupported layoutVersion: {}", metadata.layout_version),
            ));
        }
        if metadata.version.is_empty() || metadata.target.is_empty() {
            return Err(invalid_layout(
                &metadata_path,
                "version and target must be nonempty".to_string(),
            ));
        }
        if metadata.entrypoint != expected_entrypoint {
            return Err(invalid_layout(
                &metadata_path,
                format!(
                    "entrypoint {:?} does not match current executable {expected_entrypoint:?}",
                    metadata.entrypoint
                ),
            ));
        }
        if metadata.resources_dir != RESOURCES_DIRNAME || metadata.path_dir != PATH_DIRNAME {
            return Err(invalid_layout(
                &metadata_path,
                "resourcesDir/pathDir does not match the Exec node layout".to_string(),
            ));
        }

        let resources_dir = package_dir.join(RESOURCES_DIRNAME);
        if !resources_dir.is_dir() {
            return Err(invalid_layout(
                &metadata_path,
                format!("missing resources directory: {}", resources_dir.display()),
            ));
        }
        let path_dir = package_dir.join(PATH_DIRNAME);
        let path_dir = path_dir.is_dir().then_some(path_dir);
        Ok(Self {
            package_layout: Some(PackageLayout {
                package_dir: package_dir.to_path_buf(),
                resources_dir,
                path_dir,
                version: metadata.version,
            }),
        })
    }

    pub(crate) fn prepend_path_dirs(&self) -> io::Result<Vec<PathUri>> {
        let Some(layout) = &self.package_layout else {
            return Ok(Vec::new());
        };
        let Some(path_dir) = &layout.path_dir else {
            return Ok(Vec::new());
        };
        Ok(vec![PathUri::from_host_native_path(path_dir)?])
    }

    /// 安装包发布版本（manifest version）——无安装布局（开发构建）返回 None。
    pub(crate) fn package_version(&self) -> Option<&str> {
        self.package_layout
            .as_ref()
            .map(|layout| layout.version.as_str())
    }
}

fn invalid_layout(metadata_path: &Path, error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("invalid exec-server installation layout at {metadata_path:?}: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn write_executable_package(root: &Path, metadata: serde_json::Value) -> PathBuf {
        let package_dir = root.join("package");
        let bin_dir = package_dir.join(BIN_DIRNAME);
        std::fs::create_dir_all(&bin_dir).expect("create bin");
        std::fs::create_dir_all(package_dir.join(RESOURCES_DIRNAME)).expect("create resources");
        std::fs::create_dir_all(package_dir.join(PATH_DIRNAME)).expect("create path");
        std::fs::write(bin_dir.join("nova-exec-server"), b"binary").expect("write executable");
        std::fs::write(
            package_dir.join(PACKAGE_METADATA_FILENAME),
            serde_json::to_vec_pretty(&metadata).expect("serialize metadata"),
        )
        .expect("write metadata");
        bin_dir.join("nova-exec-server")
    }

    fn metadata() -> serde_json::Value {
        json!({
            "layoutVersion": 1,
            "version": "0.1.0",
            "target": "aarch64-apple-darwin",
            "entrypoint": "bin/nova-exec-server",
            "resourcesDir": "nova-resources",
            "pathDir": "nova-path"
        })
    }

    #[test]
    fn recognizes_package_and_reports_path_dir() {
        let temp = tempfile::tempdir().expect("tempdir");
        let executable = write_executable_package(temp.path(), metadata());
        let context = InstallContext::from_exe(&executable).expect("valid package");
        let layout = context.package_layout.as_ref().expect("package layout");
        assert_eq!(
            layout.package_dir,
            std::fs::canonicalize(temp.path().join("package")).expect("canonical package dir")
        );
        assert_eq!(context.prepend_path_dirs().expect("path dirs").len(), 1);
        assert!(
            context.prepend_path_dirs().expect("path dirs")[0]
                .to_string()
                .ends_with("nova-path")
        );
    }

    #[test]
    fn development_build_without_manifest_has_no_package_layout() {
        let temp = tempfile::tempdir().expect("tempdir");
        let bin_dir = temp.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create bin");
        let executable = bin_dir.join("nova-exec-server");
        std::fs::write(&executable, b"binary").expect("write executable");
        let context = InstallContext::from_exe(&executable).expect("development build");
        assert!(context.package_layout.is_none());
        assert!(context.prepend_path_dirs().expect("path dirs").is_empty());
    }

    #[test]
    fn invalid_layout_version_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut metadata = metadata();
        metadata["layoutVersion"] = json!(2);
        let executable = write_executable_package(temp.path(), metadata);
        let error = InstallContext::from_exe(&executable).expect_err("invalid layout version");
        assert!(error.to_string().contains("unsupported layoutVersion"));
    }

    #[test]
    fn entrypoint_mismatch_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut metadata = metadata();
        metadata["entrypoint"] = json!("bin/other-program");
        let executable = write_executable_package(temp.path(), metadata);
        let error = InstallContext::from_exe(&executable).expect_err("entrypoint mismatch");
        assert!(
            error
                .to_string()
                .contains("does not match current executable")
        );
    }

    #[test]
    fn missing_resources_directory_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let executable = write_executable_package(temp.path(), metadata());
        std::fs::remove_dir(temp.path().join("package").join(RESOURCES_DIRNAME))
            .expect("remove resources");
        let error = InstallContext::from_exe(&executable).expect_err("missing resources");
        assert!(error.to_string().contains("missing resources directory"));
    }

    #[test]
    fn missing_path_dir_simply_reports_no_prepend_dirs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let executable = write_executable_package(temp.path(), metadata());
        std::fs::remove_dir(temp.path().join("package").join(PATH_DIRNAME))
            .expect("remove path dir");
        let context = InstallContext::from_exe(&executable).expect("valid package without tools");
        assert!(context.prepend_path_dirs().expect("path dirs").is_empty());
    }
}
