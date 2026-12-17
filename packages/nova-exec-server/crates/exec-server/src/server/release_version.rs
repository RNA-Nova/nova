//! 在执行端元数据中带上启动时解析的包发布版本（对位 codex
//! `server/release_version.rs`；provider_id 由同模块 `build_identity.rs`
//! 在本函数结果上叠加，见该文件）。

use crate::protocol::EnvironmentInfo;
use crate::server::build_identity::INSTALL_CONTEXT;

/// 对位上游 build-info：版本取自安装布局 manifest（启动时缓存），
/// 开发构建（无 manifest）回退 "0.0.0"——与上游 source build 语义一致。
pub(super) fn local_environment_info() -> EnvironmentInfo {
    let executor_version = INSTALL_CONTEXT
        .as_ref()
        .ok()
        .and_then(|context| context.package_version())
        .unwrap_or("0.0.0")
        .to_string();
    EnvironmentInfo {
        executor_version,
        ..EnvironmentInfo::local()
    }
}

#[cfg(test)]
mod tests {
    use super::local_environment_info;

    #[test]
    fn local_environment_info_reports_package_release_version() {
        let info = local_environment_info();

        // 开发构建（无安装布局 manifest）回退 "0.0.0"（对位上游 source build）。
        assert_eq!(info.executor_version, "0.0.0");
        assert_eq!(
            serde_json::to_value(&info).expect("environment info should serialize")["executorVersion"],
            serde_json::json!("0.0.0")
        );
    }
}
