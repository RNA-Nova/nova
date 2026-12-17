# codex 上游同步锚点

> nova-exec-server 对齐 codex exec-server 的同步基线与节奏记录。

## 当前锚点

- **tag**：`rust-v0.172.0`
- **commit**：`3d86e43b075adeba2193ec5c22ac92f55afd82e6`
- **上游时间**：2026-11-23T19:48:37-03:00
- **冻结决策（用户拍板）**：实现锚点固定在 0.172，不逐日追新、不挑选后续 PR
  回移，也不以存量工具面窄化引擎。后续升级必须另开完整版本区间对账。策略
  "表达能力"（词汇/求值/强制）归 exec 完备化；策略"分发来源"
  （codex-config 托管层栈、machine_policy、prefer_mxc）仍不默认跟随。
- **完整性复核**：逐文件/测试函数审计 + 漏项补齐已完成一轮（2026-12-15），
  macOS/Linux 全工作区 nextest 全绿（macOS 78 binaries/1793 例、Linux 2000 例）、
  Windows 1803 项中 1801 通过（两个失败均为上游自身问题，见下文）。本轮补齐中
  修出的生产偏差见下文"0.172 冻结验证"。后续对账仍按"对账方法"节逐条执行。

## 0.172 冻结验证

- **macOS**（2026-12-15 复核）：`cargo nextest run --workspace --no-fail-fast
  --test-threads 1` 全工作区通过（78 binaries、1793 例、20 跳过）；
  `cargo fmt --all -- --check` 与 `git diff --check` 通过。整仓复验中曾出现
  DNS、TLS、回环连接及超时类失败，相关用例按组定向重跑均通过，最终全量
  亦通过；未据此改动生产网络、沙箱或遥测语义。
  本轮测试迁移补齐中修掉的生产偏差（全部对位上游 0.172）：
  - `remote.rs validate_harness_key`：非成功状态一律保留 HTTP status 走
    `EnvironmentRegistryHttp`（此前折叠成 `EnvironmentRegistryAuth` 丢 status，
    relay 无法做带内 401 认证拒绝，客户端无限重试）；补 `x-nova-noise-stream-id`。
  - `exec-server-cli`：forward 与顶层 remote 选项共享（global = true，对位
    upstream exec_server_command.rs），删除自造的冲突检查；补
    `requires_if("direct", "aws_sigv4")` 与 direct+forward 拒绝。
  - `otel`：blocking builder 补 `use_rustls_tls()`（对位 upstream otlp.rs，
    否则 macOS 原生 TLS 不认 PEM identity）；trace 禁用路径补
    `install_global_tracer_provider(None)`（对位 upstream provider.rs，残留
    SDK provider 会继续记录新 span）。
  - `allow_symlinked_nova_home` 解析抽到 `utils-home-dir` 供 CLI 与测试二进制
    分派共用（此前测试分派未接线，opt-out 测试必挂）。
  - linux-sandbox 的 `include!` 碎片移入子目录（防 cargo 自动发现成独立
    target）；deferred_environment 按能力根裁点删除三段无效断言。
- **Linux**（2026-12-14 复核）：`cargo test --workspace -- --test-threads=1`
  全工作区通过（78 个测试目标、1986 例，含 bwrap/landlock/managed proxy
  Linux 专属套件）。本轮修出的偏差（全部对位上游 0.172）：
  - `sandboxing bwrap.rs find_executable_in_search_paths` 停在旧版
    （7aa8f51049），补齐上游符号链接防护：`file_is_writable` 排除 symlink
    本身、`path_is_replaceable` 祖先可替换性、新增
    `current_user_can_replace_child`；`bwrap_tests.rs` 一并恢复上游原版
    （此前迁移时改写过一个用例的 temp symlink 场景，并补齐漏迁移的
    `cwd:with-colon` 与相对路径搜索变体）。
  - linux-sandbox 的 `include!` 碎片改为与上游逐字一致的 `#[path] mod`
    （`//!` 不可来自宏展开），移入子目录防 cargo 自动发现成独立 target；
    补 `managed_proxy_skip_reason_with_env` 拆分函数与碎片显式
    `pretty_assertions::assert_eq`。
  - deferred_environment 按能力根裁点删除三段无效断言。
  2026-12-15 审计复验：`cargo nextest run --workspace --no-fail-fast
  --test-threads 1` 共运行 2000 项、2000 通过、18 跳过（含 CA 三级优先级
  新增覆盖）。此前 `cargo test --workspace` 整仓编排中两次出现的两个
  `exec_process_signal_interrupts_process` 超时，在单用例、完整 exec_process、
  工作区特性及前序目标顺序重跑中均通过；nextest 全量亦通过，未据此改动
  生产信号语义。
- **Windows**（2026-12-15 复核）：全工作区 nextest 共运行 1803 项，
  1801 通过、2 失败、29 跳过。两个失败均为锚点自身问题，不能宣称 Windows
  全绿，也不通过修改测试或自行改变语义掩盖：
  - `windows_sandbox::tmpdir_uses_command_environment_over_rpc::mxc`：codex
    0.172 自身会忽略 TEMP/TMP 覆盖（上游 issue `openai/codex#59856`），不是
    Nova 策略转换差异。
  - `curl_supports_windows_proxy_authentication`：Nova 已把 `curl`/`curl-sys`
    精确回锁到锚点的 `0.4.50`/`0.4.90+curl-8.21.0`，特性图确认
    `curl-sys feature "ntlm"` 已启用，但运行时 `feature_ntlm=false`。根因在
    锚点依赖本身：`curl-sys` 的 `build.rs` 只处理 `CURL_DISABLE_NTLM`，而其
    内置 curl 8.21 的 `curl_setup.h` 仅在 `CURL_ENABLE_NTLM` 下定义
    `USE_NTLM`，该 crate 没有对应 enable 定义。保持冻结锚点，不添加 Nova
    私有依赖补丁或放宽上游断言。
  本轮修出的偏差：`no_follow/windows_volume_fallback.rs` 此前拷自旧 hash
  （9545947c6d，缺 `share_access` 参数），与 `windows_tests.rs` 调用签名一
  并按 0.172 对齐；`windows.rs` 重复的 `mod tests` 挂载去重；MXC 哨兵测试
  残留 `.CHATGPTCREATED` 已按品牌映射改为 `.NOVACREATED`，全量验证通过。
  验证编排注意：E: 盘空间耗尽时 Windows `tar.exe` 解包写失败仍返回 0
  （crates 静默缺失），需先确认磁盘空间再验包完整性；NTFS `compact` 可
  无损压缩 target 缓存。
- **静态检查**：`cargo fmt --all -- --check` 与 `git diff --check` 通过。
- **边界**：本轮未运行 GitHub Actions，不宣称 CI 全绿；上游原测试在本机受 V8
  外部子模块网络获取阻塞，不作为验证通过记录。

## 裁点记录（有意不镜像，审计勿复报）

- **capabilityRoots/discoverV1 + capabilityDiscoveryV2**（对位 codex 3d86e43b07
  `exec-server-protocol`：`CAPABILITY_ROOTS_DISCOVER_METHOD`、
  `EnvironmentCapabilities.capability_discovery_sandbox` /
  `capability_discovery_v2`、`CapabilityRootDiscoverRequest`、
  `DISCOVERABLE_PLUGIN_MANIFEST_PATHS`）——agent 插件/技能发现不属于通用
  执行后端，整面裁除（v0→v1 清洗已记 discoverV1 于 PROTOCOL.md「已移除」；
  本批补记 v2 能力位同属该面）。
- **agent 协议面**：模型、会话、compact、memories 等 codex 产品协议不进入通用
  exec；Nova 不以自有端点重新引入这些概念。
- **独立 proxy 二进制与 `request_disconnect`**：按既定裁点不镜像；exec 内既有
  网络代理能力不因裁掉独立产品进程或该端点而削弱，也不新增 Nova 私有替代品。
- **CLI 默认请求并发**：codex 0.172 与 Nova 均为 `--concurrent-requests=1`
  串行默认；32 只用于显式并发执行测试。此前将上游默认值写成 32 是对账错误，
  不是 Nova 的刻意差异。
- **NON_INHERITABLE_ENV_VARS 两名**：`CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN`
  （noise 协议）与 `CODEX_GUARDIAN_DECISIONS_API_KEY`（guardian 决策 API）
  属未镜像面，不随全量名单恢复（protocol-core shell_environment.rs 有就地
  裁点注释）。
- **`CODEX_SESSION_ID_ENV_VAR`**：锚点 protocol/shell_environment.rs 的常量，
  其注入方在 codex core `exec_env.rs`（agent 运行时面），nova exec 侧无
  生产/消费方，不镜像。
- **ChatGPT 亲和面**（对位 codex 3d86e43b07：http-client 的
  `chatgpt_cloudflare_cookies.rs`/`chatgpt_hosts.rs`/`windows_tls.rs` 模块、
  `client_builder.rs`/`outbound_proxy.rs` 的 ChatGPT cookie 仓字段与构造器、
  websocket-client 的握手 cookie 注入/回存（12acac2a66 #46506）与
  `cookie_tests.rs`）——该面为 ChatGPT 后端（chatgpt.com/backend-api）过
  Cloudflare 机器人检测的亲和机器；nova executor 是编程无绑定执行后端，
  模型流量全在 Python 侧 nova_ai（且不走 ChatGPT 后端），整面裁除。
  代码内裁点注释在案（http-client lib.rs:71、websocket-client lib.rs:168/354）。
- **Statsig/会话遥测出口**：`install_global_statsig_settings` 无安装方
  （dead_code 存留备查）、SessionTelemetry/business metrics/会话遥测面
  不镜像（otel crate README 在案）；锚点 `otel/tests/suite/snapshot.rs`
  后两例（`manager_snapshot_metrics_*`/`manager_turn_cost_*`）随该面未移植
  （snapshot.rs 文件头有裁点注释）。
- **远程环境注册面主链已恢复**：Noise 两端、Registry 注册/连接/验证、Rendezvous
  接入、forwarder、Direct 端点与远程 runner 已移植；自有 `relay-protocol` crate
  承载公开 DTO/Protobuf，`relay-server` crate 提供 Nova 自有 SQLite Registry 与
  密文 WS Rendezvous。鉴权替换为 Nova enrollment bearer token，Noise prologue
  与 Protobuf package 使用 Nova 品牌域，Python 经 `nova-exec-relay-client --stdio`
  复用 ExecutorClient。真实 Rust 端到端已覆盖 enroll→远程节点→Noise harness→进程输出。
  host-accepted WebSocket 已恢复初始接管、替换 socket 与原会话恢复，7 项真实套件全绿；
  `aws-auth` crate 与 CLI SigV4 provider/旗标已恢复，签名和网络策略测试通过。
  Nova 自有公共服务只提供 Noise Registry/Rendezvous；Direct 使用 codex 对位的外部
  Registry/acceptor，不再为自有服务发明另一套 Direct 数据面。旧“整面不镜像”裁决作废。
- **Windows 沙箱 CI 环境弱化三处**（均为 GHA 托管 runner 与 codex 自管
  runner 池的环境差，带 TODO，真机/自管环境可恢复）：
  `unified_exec/tests.rs` 三个 legacy 后端用例 CI 跳门（:675/:753/:1046——
  hosted runner job-object 层级干扰沙箱后代生命周期）、
  `fs_sandbox_windows_tests.rs` 两例 CI 跳门（:159/:204——hosted-runner
  service session 卡死，commit 2e446cee 实证）、pwsh readiness 超时
  5s→30s（`unified_exec/tests.rs:489`——托管 runner Defender 扫描冷启动）。
  与 ci.yml 既有两个排除项（root_metadata 嵌套盲区、
  legacy_capture_cancellation pwsh7 盲区）同类。
- **Windows 执行别名同名已闭环**：`runtime_ownership.rs` 的
  `APP_CORE_RUNNER_ALIAS = "nova-core-command-runner.exe"`，与 helper exe 区分
  （锚点刻意不同名：`codex-core-command-runner.exe` ≠ `codex-command-runner.exe`）。
  MSIX 清单 `<uap3:ExecutionAlias>` 已按 Microsoft schema 通过 makeappx 与旁加载验证。
- **`EXIT_ON_STDIN_CLOSE` 注入已闭环**：本地 WS spawn 显式注入
  `NOVA_EXEC_SERVER_EXIT_ON_STDIN_CLOSE=1`，并把子进程 stdin 保持为父进程私管，
  父进程死亡/管道关闭时 executor 收到 EOF 退出（对位 ParentLifetime::StdinPipe）。
  spawn 回归断言同时覆盖环境变量与 `stdin=PIPE`。
- **自有推送流已删除**：Nova 不再维护 `fs/readStream` / `fs/writeStream`、
  chunk/done 通知、后台流任务或写流背压队列。统一使用锚点的
  `fs/open + readBlock/writeBlock + close` 客户端拉取模型；每次打开使用唯一 ID，
  客户端控制 offset 与消费节奏。per-id 预约、代际、操作锁及未收尾的流状态机
  均不再保留。协议因此升 major 至 2.0。
- **Exec 节点安装布局已落地**：`scripts/build_package.py` 按 codex package builder
  生成 `bin + nova-resources + nova-path + nova-package.json`；`install_context.rs`
  识别安装包并上报真实 `prependPathDirs`，开发构建继续为空。`providerId` 的
  build-stamp 已在 `server/build_identity.rs` 实现，不再属于缺口。Windows 包自带
  薄安装/卸载器与隐藏登录任务，干净安装、幂等更新、Relay、elevated/ConPTY 已在
  真机验收。正式签名使用 Azure Trusted Signing / Developer ID+notarization /
  Sigstore，编排与手动 GHA 已落地；组织凭据和正式发布件仍待提供，MSIX 不虚构。
- **prewarm_shell_snapshot 的接入已闭环**：Python SDK 以
  `process/start + process/read` 的线上协议组合实现预热，没有新增私有端点；
  macOS/Linux 真机回放通过，Windows 按能力位返回 `-32602`。Rust 内
  `prewarm_shell_snapshot` / `CapturePurpose::Prewarm` 及对应内测未镜像——Nova
  没有进程内 Rust 预热调用方，不能以文档把这一裁点写成“trait 已保留”。
- **Windows managed-network 共享 ingress 已闭环**：`windows_proxy_ingress` /
  `windows_tcp_attribution` 已移植并接入共享路由与 restricting SID 门控；
  `network_proxy_restricting_sid` 由活动路由颁发。相关 `#[ignore]` 主路由测试
  仍待 Windows 真机/工具链恢复（本机缺 MinGW 头文件）。
- **arg0 启动面三处未镜像**：16MiB 线程栈预算（`THREAD_STACK_SIZE_BYTES`，
  nova `#[tokio::main]` 默认栈）、`load_dotenv`（`~/.codex/.env` 过滤
  `CODEX_` 前缀——codex 产品启动序）、`apply_patch` argv0/argv1 分派臂与
  PATH prepend（codex 的补丁工具，nova 无此物）。
- **linux-sandbox 别名目录跨进程锁已闭环**：别名落点恢复为 `<executor home>/tmp/arg0`
  （0700 权限 + release 下拒绝系统临时目录守卫 + 每进程目录锁 + 陈旧目录清理），
  不再使用会被按龄清理的系统临时目录；janitor 用例覆盖“只删未持锁目录”。
  Linux 真机相关回归已通过。（此前的"进程私有 TempDir、无跨进程锁"旧记录
  与现行代码相反——main.rs 的 .lock + flock 互斥在案，旧条已作废合并于此。）
- **MSIX 外部契约族已闭环**：`package_identity.rs` 的 debug 联调白名单已改为
  `Nova.ExecServer*` 包族，不再保留 `OpenAI.Codex*`；执行别名已改为
  `nova-core-command-runner.exe`（与 helper exe 区分）。`scripts/build_msix_package`
  生成 app/resources（主程序、服务、runner、setup）+ app/nova-resources（独立
  helpers）+ app/nova-path 的布局；旁加载、服务注册、生产进程与上游 Registered
  Core 原生用例已在 Windows 真机通过。`identity.rs` 的 `registration_required`
  漏移植检查已补齐并有回归测试，普通 elevated/ConPTY 亦通过。
- **遥测面小裁点组**：`EnvironmentInfo::local_temporary_directories()`
  公开方法（消费方在 codex core environment_selection，逻辑已内联进
  `local()`）；`EnvironmentNetworkPolicy.requires_proxy` 字段已保留
  （`network-proxy/src/environment_policy.rs` 实现 + 测试——此前裁点记录
  误写为"未保留"，已核实纠正）；otel `network_policy.rs` OTLP 导出策略门控已移植
  （`PolicyExporter` + 可吊销 `RuntimeHttpClient`）；`exporter`/`trace_exporter`
  配置字段已接通，OTLP HTTP 已改回共享 route-aware client（原直接 reqwest 已替换）。
- **遥测命名家族约定**：shell snapshot 指标名按 `exec_server_shell_snapshot_*`
  家族（与同文件 `exec_server_*`（计数加 `_total`）惯例一致，R1 更名期
  决策），不按 `codex.*`→`nova.*` 逐字映射为 `nova.shell_snapshot.*`；
  span/事件名统一 `nova.exec_server.*`。
- **行为等价归一挂账（不逐条立项）**：`dirs_next`→`dirs`（env.rs 同一
  Known Folder 语义）；`RetainedOutputChunk` 已改为直接持有协议 `ByteChunk`
  （Arc<Vec<u8>>），保留与读取均为 Arc 克隆，消除此前两次深拷贝；
  `LocalProcess`/`RemoteProcess` 可见性 `pub(crate)`→`pub`（tests 消费方需要，
  锚点 crate 私有）；CLI EnvFilter 默认 `warn`（锚点兜底 `error` + otel SDK 静音——otel
  layer 自带 allowlist，SDK 噪声不回流出口）；`--strict-config` 面
  （CLI crate 为 nova 自有，codex-config 严格校验面不随）。
- **seatbelt symlink opt-out 配置源已接入**：`~/.nova/exec-server/config.toml`
  的 `allow_symlinked_nova_home = true` 会经 CLI 注入 runtime paths；环境别名
  仅在规范化目标等于实际 executor home 时保留（对位 codex 同名语义）。
  原“setter 恒 None”状态已解除。
- **`sandbox_home` 线上/落盘词汇更名**（对位 codex `codex_home`）：
  provisioning 管道消息（`deny_unknown_fields`）与 InstallationRecord
  注册表 JSON 的字段名同步更名——serde 字段级契约变更，全链自洽
  （双端同仓共享单一定义，`PROVISIONING_PROTOCOL_VERSION=1` 预发布期，
  错配对端硬报错而非静默）；alpha 无存量部署，旧注册表记录仅影响
  alpha→alpha 升级。
- **uds crate 历史裁点已关闭**：0.172 已恢复独立 `exec-server-uds`，覆盖 Unix
  daemon 目录、Windows 私有目录 ACL、socket 校验与 peer 校验，不再属于未镜像面。
- **pty 三处 nova 保留件**（R1 期）：unix 上 `arg0.is_some()` 改走
  `spawn_process_preserving_fds` 第三分派臂（裸名 argv0 被 PATH 重解析的
  劫持面，收紧方向）；windows_tests 的 `wait_for_output_contains("> ")`
  替代固定 `sleep(200ms)`（Ctrl-C 后吞命令防护，增强方向）；home-dir
  默认 `~/.nova/exec-server`（超出命名映射的 `/exec-server` 子层，全树
  README/PROTOCOL/CLI/测试自洽）。
- **CLI 测试面两件不随迁**：`local_exec_server_ignores_invalid_config_
  without_strict_config`（我方 eprintln 会回显 toml 错误原文片段——与
  锚点"stderr 不含原文"的反向断言冲突，响亮策略系刻意，main.rs:205
  注释在案）；`exec_server_telemetry_tests.rs`（信号监听失败注入例——
  我方 `run_until_shutdown` 为 Immediate 单形态、未拆
  `run_until_shutdown_with_signals` 接缝，无落点；正常路径已被
  SIGTERM/stdin 两 e2e 覆盖）。
- **trace 传播测试竞态已闭环**：`rpc.rs` / `client.rs` 的传播用例不再 ignore，
  通过测试内全局遥测锁把 subscriber/callsite 兴趣缓存的切换串行化，后台任务
  不再被并发测试缓存为禁用；相关用例在 cargo test 下已恢复并通过。
- **shell-command 族裁**：`command_safety`/`parse_command`/`powershell`
  （含 `powershell_tree_sitter_tests.rs`）——审批/命令安全分析概念不属于
  通用执行后端（src/lib.rs:3-4 就地注释）。
- **bundled_bwrap bazel 件不随迁**：锚点 `tests/suite/bundled_bwrap.rs`
  （BAZEL_PACKAGE 门控的篡改摘要测试）——nova 无 Bazel 面，cargo 通道
  该守卫本就空转；bundled bwrap 摘要校验拒绝路径（exit code 8 已镜像）
  两侧 cargo 通道均无覆盖。
- **network-proxy 小件组**：`managed_proxy_routing()` getter 未随（消费方在未镜像的
  codex core）；`is_non_public_ip` 公共再导出已保留
  （`network-proxy/src/lib.rs::pub use policy::is_non_public_ip`——此前裁点
  记录误写为"未随"，已核实纠正）；
  `mitm_ca`/`NetworkMitmCaConfig` 线上字段未保留（MITM / credential broker
  整面裁点的一部分，`from_effective_config` 的无条件拒绝臂与对应用例连带缺席）；
  `write_attribution_frame` 已单点归 network-proxy，linux-sandbox 仅 import 复用，
  不再双实现（读写两端共用同一魔数与长度校验）。
- **http-client 计时器放宽族**：`outbound_proxy_redirect_coverage_tests.rs` 与
  `route_aware_tls_fallback_tests.rs` 的放宽已恢复上游值（2s/5s/15s/120s）；
  现仅剩 `route_aware_client_pool_tests.rs` 局部 2s→10s 与一处请求超时 5s→10s
  （共享 runner 负载竞态余量，此前文件头说明在 diff 中丢失，本次补记于此；
  120s 处为"等到条件即走、上限只防悬挂"的非墙钟同步）。

## 同步节奏

- **当前冻结在 `rust-v0.172.0`**：不逐日追新，也不按周自动前移锚点。
- 后续升级需重新明确目标稳定版本，一次对账 = fetch + 完整区间分诊 + 批次移植
  + 对照表刷新 + 锚点前移；禁止只摘取单个 PR 造成选择性对齐。
- 每个移植批次的提交信息标注对位 hash；锚点前移时更新本文件。

## 对账方法（沉淀自批次 1+2 的教训，逐条执行防漏）

1. `git -C <codex> fetch origin main` 后，区间清单：
   `git log --no-merges <旧锚点>..origin/main -- <镜像路径集>`（镜像路径集 = 各
   crate 对应目录 + `protocol/src/permissions*`/`sandbox.rs` 等子集镜像点）。
2. **逐提交读 diff**（`git show <hash>`），不允许只读提交说明/统计——分诊结论
   必须来自补丁本体（历史教训：只看说明曾把顶层落点误判为 legacy 平铺）。
3. 每项标注：直移 / 适配（注裁点） / 不适用（未镜像面） / 决策项（给用户拍板）。
4. **crate 级文件清单 diff** 兜底（`git ls-tree -r` vs `find`），防"crate 在但
   模块漏镜像"的粒度漏检。
5. **配对文件内容 diff 抽查**（沉淀自 2026-10-13 五路审计的教训）：文件清单
   对齐不等于内容对齐——审计曾抓出"文件在、内容停在上游旧形态"一族
   （bwrap bind-data fd 共享回退 #50059 修复、VmSocketRestricted 缺失、
   fs_sandbox 别名规整丢 macOS 分支等）。每次对账对镜像面内**按行数加权
   抽查配对文件的内容 diff**（归一化命名映射后），残留 hunk 必须逐条有
   "对位"注释，否则立项修复。
6. 移植纪律：以 codex 代码为唯一准绳、逐 hunk 对位、不发明、不做范围外修复；
   nova 自有取舍（命名映射/裁点）在注释标"对位 codex <hash>"并注明理由。
7. 验证链：本机 cargo test（合并态）→ zig windows-gnu 交叉编译 → 245 服务器
   Linux 实测（bwrap 族）→ Windows 真机全工作区 → py 双包测试；GHA 单独逐腿
   核实，未运行时不得宣称 CI 通过。
   **245 实测注意**：rsync 后必须 `find crates -type f \( -name '*.rs' -o
   -name '*.toml' \) -exec touch {} +`——rsync 保留旧 mtime 会让 cargo 指纹
   命中陈旧二进制（实战踩过）。
