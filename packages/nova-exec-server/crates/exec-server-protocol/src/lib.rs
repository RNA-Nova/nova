mod environment_config;
mod network_policy;
mod process_id;
mod protocol;
pub mod rpc;

pub use environment_config::*;
pub use network_policy::*;
pub use process_id::ProcessId;
pub use protocol::*;
pub use rpc::*;

/// nova-exec-server 线上协议版本（"major.minor"——major 不等即不兼容，minor 只增能力）。
///
/// 1.0 = 通用执行后端清洗后的首个协议面（process/fs/pty/environment/http）。
/// 1.1 = 新增 fs followSymlinks 选项、process/start shellSnapshot 参数与
///       readStream/writeStream/shellSnapshotV2 能力位（均为可选增量，向后兼容）。
/// 1.2 = initialize 响应捎带 environmentInfo（可选，旧服务端缺省），EnvironmentInfo
///       新增 userHomeDir/platformOs/tempDir 可选字段（均为可选增量，向后兼容）。
/// 1.3 = 托管网络代理落地：networkProxyLaunch 能力位如实宣告 true，
///       新增 network/policyDecision 审计通知（仅 process/start 携带 networkProxy
///       时由服务端发出，可选增量，向后兼容）。
/// 1.4 = 恢复 environmentConfig/read 端点（nova 语义：executor 代读本机
///       user 层 ~/.nova/exec-server/config.toml（TOML）与 project 层
///       <cwd>/.nova/settings.json（JSON），按键路径投影回传层栈，不合并不裁决），
///       environmentConfigRead 能力位回 true（可选增量，向后兼容）。
/// 1.5 = 补 httpHeaderEnvVars 能力位（http/request 的 valueEnvVar 机制早已实现，
///       仅宣告缺位——如实宣告 true；可选增量，向后兼容）。
/// 1.6 = 能力位归位：补回 sandboxedFileStreaming 约束位（fs 流式通道可按请求
///       装配沙箱执行——readStream 沙箱开门取 fd、writeStream 长命沙箱 helper，
///       如实宣告 true）；撤除 readStream/writeStream 两个端点存在位
///       （端点存在不配位——约束才配位；端点本身不变，可选增量，向后兼容）。
/// 1.7 = codex 上游 additive 跟进：EnvironmentInfo 补 executorVersion（缺省
///       "0.0.0"，服务端盖印 crate 版本）/providerId（缺省省略，nova 无
///       build-stamp 基建）/prependPathDirs（空即省略）；ExecParams 补 metadata
///       归因（存而不取）；ManagedNetworkSandboxContext 补 allowUnixSockets/
///       dangerouslyAllowAllUnixSockets（缺省受限）；ProcessSandboxType 补
///       windowsMxc 枚举值、windowsSandboxLevel 字段承载 WindowsSandboxSelection
///       （新增 "mxc" 值，实现未移植，下发即 invalid_params），删除
///       windowsSandboxPrivateDesktop 字段；客户端入站请求限 8KiB（数据面通知
///       2MiB、tracestate 512B 裁剪）；fs/open 补 mode（read|replace，replace
///       暂拒）与 fileWriteStreaming 能力位（恒 false）（全部可选增量，
///       windowsSandboxPrivateDesktop 删除一项对位 codex a633ebc124 同步执行）。
/// 1.8 = EnvironmentCapabilities 补 windowsMxc 位（对位 codex 同名位：windows 端
///       按 mxc-sandbox 可用性如实上报，非 windows 恒 false——MXC 实现本体已随
///       Windows 批次落地，此前缺位导致客户端无法发现；可选增量，向后兼容）。
/// 1.9 = 可写文件流落地（对位 codex c39bfa4c8f/d25c114d49）：fs/open 的 replace
///       模式生效（创建/截断写打开），新增 fs/writeBlock（显式 offset 定位写，
///       非空块 ≤1MiB，写区间不得超 i64 上限），fileWriteStreaming 能力位翻
///       true；fs/open|readBlock|writeBlock|close 句柄表容量有界（128/连接，
///       在飞行打开也占槽），句柄文案由 "file read handle" 泛化为 "file handle"
///       （可选增量，向后兼容——读打开语义不变）。
/// 1.10 = fs 策略语义修正组（对位 codex 2926014075/34e74fda0e/c53f342fec/
///        841b5490b2/a4ee536f01/645b683a9e）：FileSystemSandboxContext 策略 cwd
///        改必填并新增 policyContext 子对象承载策略目录（可选增量，向后兼容——
///        legacy 平铺字段入口解析照旧）；全部 fs 操作按读/写各自权限档分流
///        （全盘整读不再被写株连进沙箱）；策略匹配 URI-native（执行机路径约定
///        解析、组件边界歧义 fail-closed）；deny-read 按执行机路径语义
///        （Windows glob 大小写不敏感）；EnvironmentCapabilities 补
///        linuxRootWritePreservesDevices/
///        linuxApprovedRootWritePreservesRestrictions 两位（opt-in，false 省略）。
/// 1.11 = policyContext 终态化：删除 v1.10 沿 codex 841b5490b2 保留的 legacy
///        平铺 `cwd`/`workspaceRoots` 双形状字段（nova 从未对外发布，没有老
///        客户端存在，不背 legacy 包袱）——策略目录只经 policyContext 承载；
///        保留"客户端整个省略 policyContext 时 executor 入口回退自身 cwd"
///        的人机工学（**形状不兼容演化**，客户端须同步升级）。
/// 1.12 = fs/writeStream 收编句柄族底层 + 上传断点续传（nova 自有通道）：
///        writeStream 与 fs/open 共享开门链路（沙箱开门 fd 传递），chunk 经与
///        writeBlock 共享的定位写核心落每流追加游标；`FsWriteStreamParams`
///        新增可选 `offset`（Some(n) = 不截断、从 n 续写，越界/缺失文件 n>0
///        拒绝）；**中断语义翻转：中止/断连不再删半成品**，文件留在盘上
///        （对齐 writeBlock/scp，为续传让路）；长命沙箱 helper 写管道拆除。
///        （可选增量：新增 optional 字段，minor 纪律）
///        后补（版本号未动，语义透明增量）：队列有界背压——chunk 通知
///        fire-and-forget，队列满（领先落盘 16 块）流终态失败、done 报 -32600
///        "queue full"（ResourceBusy 归 -32600，与兄弟违规同档）；done 一次性
///        （done 后句柄摘除，重复/断连后 done 均 -32004）；并发同名句柄拒绝
///        竞态安全化（per-id 在飞预约，重复 ID 在碰文件前即拒——此前并发
///        分发下落表复查才拒、败者截断副作用已发生）；py 客户端权限内层
///        键名归正 snake_case（file_system/glob_scan_max_depth/
///        missing_path_behavior——py 侧曾误配 camelCase alias）。
/// 1.13 = FileSystemSandboxContext 补可选 `sandboxOverride`（对位 codex
///        622e9e3696）：控制面选定的沙箱覆盖决策（noOverride 默认 /
///        escalatedSandboxWithRestrictions / bypassSandboxFirstAttempt）
///        随行进 executor 作观测用途——从不作为放宽权限的授权，也不改变
///        沙箱命令；缺省回退 noOverride，序列化省略该默认值（可选增量，
///        minor 纪律，向后兼容）。同批落地沙箱完整性检查（对位 codex
///        11da6b9edc/3342ee8c07/d9960e12bb/b5c37c35fd/c2eb1f42a0/cba716c0f1），
///        纯观测遥测，不改变线上契约形状。
/// 2.0 = 删除 Nova 自有推送式 readStream/writeStream 及 chunk/done 词汇，统一 codex
///        fs/open + readBlock/writeBlock + close 的客户端拉取模型；公开 RPC 删除属于
///        major 变更。
pub const PROTOCOL_VERSION: &str = "2.0";
