//! Command construction for background processes that must not allocate a Windows console.
//!
//! 对位 codex `codex-utils-process`；实现归独立 utils-process crate，本模块仅保留
//! Windows 沙箱既有内部调用路径。

pub use nova_exec_server_utils_process::background_command;

#[cfg(all(test, windows))]
#[path = "background_command_tests.rs"]
mod tests;
