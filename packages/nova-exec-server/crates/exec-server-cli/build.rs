fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    // Windows 26200 上，exec-server 自分身作为 fs sandbox helper 在 restricted-token 下
    // 启动时，user32/ole32/shell32 的 DLL 初始化会失败（0xc0000142）。fs helper 不进入
    // 交互桌面/COM/Shell 路径；delay-load 只改变这些 DLL 的加载时机，不改变沙箱策略、
    // 协议形状或 process/fs/PTY 执行语义。
    for dll in ["user32.dll", "ole32.dll", "shell32.dll"] {
        println!("cargo:rustc-link-arg=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-lib=delayimp");
}
