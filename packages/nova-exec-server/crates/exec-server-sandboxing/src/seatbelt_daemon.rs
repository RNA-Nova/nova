//! 特权 daemon socket 目录的强制路径与网络保护。
//!
//! 对位 codex 39f4277087：`sandboxing/src/seatbelt_daemon.rs`（protection_policy）。
//! 目录函数（shared_daemon_socket_directory /
//! prepare_shared_daemon_socket_directory）归 `nova-exec-server-uds` 独立
//! crate——对位上游 uds 的同一划分；本文件只保留 seatbelt 保护策略。
//!
//! 预封语义：daemon 目录路径固定且不依赖 HOME/TMPDIR/配置——沙箱档案在
//! daemon 存在之前就拒绝一切读写/连接/祖先改名，防止沙箱内进程在公认路径
//! 抢占埋点（squatting），未来 daemon 形态落地当天保护即自动生效。

#[cfg(target_os = "macos")]
use crate::seatbelt::SeatbeltPreparationError;
#[cfg(target_os = "macos")]
use std::path::Path;

/// Mandatory pathname and network protections for privileged daemon sockets.
/// Emit these after all grants, including implicit platform access.
/// （对位 codex `seatbelt_daemon.rs::protection_policy` 逐行）
#[cfg(target_os = "macos")]
#[allow(dead_code)] // crate 根实例的副本无人消费（消费方走 seatbelt::daemon）
pub(super) fn protection_policy(directory: &Path) -> Result<String, SeatbeltPreparationError> {
    let quoted = serde_json::to_string(&directory.to_string_lossy())
        .map_err(|error| SeatbeltPreparationError::FileSystem(error.to_string()))?;
    let mut rules = vec![format!(
        "(deny file-read* file-write* (literal {quoted}) (subpath {quoted}))\n\
         (deny network-outbound (remote unix-socket (subpath {quoted})))"
    )];
    // Moving an ancestor would relocate the entire protected subtree beyond
    // both pathname rules. Only unlink is denied; sibling writes still work.
    for ancestor in directory.ancestors().skip(/*n*/ 1) {
        let quoted = serde_json::to_string(&ancestor.to_string_lossy())
            .map_err(|error| SeatbeltPreparationError::FileSystem(error.to_string()))?;
        rules.push(format!(
            "(deny file-write-unlink (require-all (vnode-type DIRECTORY) (literal {quoted})))"
        ));
    }
    Ok(rules.join("\n"))
}
