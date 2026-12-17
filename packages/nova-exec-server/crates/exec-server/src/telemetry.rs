use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use nova_exec_server_otel::MetricsClient;
use tracing::warn;

/// 注册面签发的身份，取自 executor 经认证的 relay 连接。
/// （对位 codex 39f4277087 `telemetry.rs`；由远程注册 runner 注入 ConnectionProcessor）
pub(crate) struct ExecutorRegistration {
    pub(crate) environment_id: String,
    pub(crate) executor_registration_id: String,
}

impl ExecutorRegistration {
    pub(crate) fn new(environment_id: String, executor_registration_id: String) -> Option<Self> {
        if [&environment_id, &executor_registration_id]
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 256 || id.chars().any(char::is_control))
        {
            return None;
        }
        Some(Self {
            environment_id,
            executor_registration_id,
        })
    }
}

const CONNECTIONS_ACTIVE_METRIC: &str = "exec_server_connections_active";
const CONNECTIONS_ACTIVE_DESCRIPTION: &str = "Number of active exec-server connections.";
const CONNECTIONS_TOTAL_METRIC: &str = "exec_server_connections_total";
const CONNECTIONS_TOTAL_DESCRIPTION: &str = "Total number of accepted exec-server connections.";
const REQUESTS_TOTAL_METRIC: &str = "exec_server_requests_total";
const REQUESTS_TOTAL_DESCRIPTION: &str = "Total number of exec-server requests.";
const REQUEST_DURATION_METRIC: &str = "exec_server_request_duration_seconds";
const REQUEST_DURATION_DESCRIPTION: &str = "Duration of exec-server requests in seconds.";
// 对位 codex 39f4277087：端到端总时长（含排队），从解码接收至响应入队或断连
const REQUEST_TOTAL_DURATION_METRIC: &str = "exec_server_request_total_duration_seconds";
const REQUEST_TOTAL_DURATION_DESCRIPTION: &str = "Total exec-server request duration in seconds, including queueing, from decoded receipt until response enqueue or disconnection.";
const REQUEST_QUEUE_DURATION_METRIC: &str = "exec_server_request_queue_duration_seconds";
const REQUEST_QUEUE_DURATION_DESCRIPTION: &str =
    "Time exec-server requests spend queued before execution in seconds.";
const PROCESSES_ACTIVE_METRIC: &str = "exec_server_processes_active";
const PROCESSES_ACTIVE_DESCRIPTION: &str = "Number of active exec-server processes.";
const PROCESSES_FINISHED_TOTAL_METRIC: &str = "exec_server_processes_finished_total";
const PROCESSES_FINISHED_TOTAL_DESCRIPTION: &str =
    "Total number of finished exec-server processes.";
const PROCESS_DURATION_METRIC: &str = "exec_server_process_duration_seconds";
const PROCESS_DURATION_DESCRIPTION: &str = "Duration of exec-server processes in seconds.";
const REMOTE_REGISTRATION_TOTAL_METRIC: &str = "exec_server_remote_registration_total";
const REMOTE_REGISTRATION_DURATION_METRIC: &str =
    "exec_server_remote_registration_duration_seconds";
const REMOTE_RENDEZVOUS_TOTAL_METRIC: &str = "exec_server_remote_rendezvous_connect_total";
const REMOTE_RENDEZVOUS_DURATION_METRIC: &str =
    "exec_server_remote_rendezvous_connect_duration_seconds";
const REMOTE_RECONNECTS_TOTAL_METRIC: &str = "exec_server_remote_reconnects_total";
// shell snapshot 捕获（executor 内缓存登录 shell 状态）——毫秒直方图 + 计数，
// tags 携带 version=v2 / success / failure_reason，对齐上游 codex.shell_snapshot 语义
const SHELL_SNAPSHOT_TOTAL_METRIC: &str = "exec_server_shell_snapshot_total";
const SHELL_SNAPSHOT_DURATION_METRIC: &str = "exec_server_shell_snapshot_duration_ms";
// 对位 codex 588f616e8b：每条命令的快照使用/等待观测——上游
// codex.shell_snapshot.command / codex.shell_snapshot.wait_ms，按本文件
// codex.* → exec_server_*（计数加 _total）命名惯例改名
const SHELL_SNAPSHOT_COMMAND_TOTAL_METRIC: &str = "exec_server_shell_snapshot_command_total";
const SHELL_SNAPSHOT_WAIT_METRIC: &str = "exec_server_shell_snapshot_wait_ms";

#[derive(Clone, Copy)]
pub enum ConnectionTransport {
    Stdio,
    WebSocket,
    Relay,
}

impl ConnectionTransport {
    fn metric_tag(self) -> &'static str {
        match self {
            Self::Stdio => "stdio",
            Self::WebSocket => "websocket",
            Self::Relay => "relay",
        }
    }
}

pub(crate) fn record_recovery_retention_expired(reason: &str, retention: Duration) {
    // 对位 codex 0.172 telemetry.rs record_recovery_retention_expired：
    // 会话/RPC 输出恢复保留窗过期事件（log_only 通道）。
    tracing::event!(
        target: "nova_exec_server_otel.log_only",
        parent: None,
        tracing::Level::INFO,
        event.name = "nova.exec_server.recovery_retention_expired",
        reason,
        retention_limit_ms = retention.as_millis() as u64,
    );
}

#[derive(Clone, Default)]
pub struct ExecServerTelemetry {
    inner: Option<Arc<ExecServerTelemetryInner>>,
}

struct ExecServerTelemetryInner {
    metrics: MetricsClient,
    active: Arc<Mutex<ActiveCounts>>,
}

#[derive(Default)]
struct ActiveCounts {
    // 对位 codex 0.172：Relay 独立计数（此前并入 websocket_connections，
    // transport=relay 的 gauge 从未注册）。
    relay_connections: i64,
    stdio_connections: i64,
    websocket_connections: i64,
    processes: i64,
}

impl ActiveCounts {
    fn connections(&self, transport: ConnectionTransport) -> i64 {
        match transport {
            ConnectionTransport::Relay => self.relay_connections,
            ConnectionTransport::Stdio => self.stdio_connections,
            ConnectionTransport::WebSocket => self.websocket_connections,
        }
    }
}

pub struct ConnectionMetricGuard {
    telemetry: ExecServerTelemetry,
    transport: ConnectionTransport,
}

pub(crate) struct ProcessMetricGuard {
    telemetry: ExecServerTelemetry,
    span: tracing::Span,
    started_at: Instant,
    result: &'static str,
}

impl ExecServerTelemetry {
    pub fn new(metrics: MetricsClient) -> Self {
        let active = Arc::new(Mutex::new(ActiveCounts::default()));
        register_active_gauges(&metrics, &active);
        Self {
            inner: Some(Arc::new(ExecServerTelemetryInner { metrics, active })),
        }
    }

    pub fn connection_started(&self, transport: ConnectionTransport) -> ConnectionMetricGuard {
        self.with_inner(|inner| {
            inner.adjust_connection_count(transport, /*delta*/ 1);
            inner.counter(
                CONNECTIONS_TOTAL_METRIC,
                CONNECTIONS_TOTAL_DESCRIPTION,
                &[("transport", transport.metric_tag())],
            );
        });
        ConnectionMetricGuard {
            telemetry: self.clone(),
            transport,
        }
    }

    pub(crate) fn request_completed(
        &self,
        method: &'static str,
        result: &'static str,
        duration: Duration,
        // 对位 codex 39f4277087：第 4 参为含排队的端到端总时长
        total_duration: Duration,
    ) {
        self.with_inner(|inner| {
            let tags = [("method", method), ("result", result)];
            inner.counter(REQUESTS_TOTAL_METRIC, REQUESTS_TOTAL_DESCRIPTION, &tags);
            inner.duration(
                REQUEST_DURATION_METRIC,
                REQUEST_DURATION_DESCRIPTION,
                duration,
                &tags,
            );
            inner.duration(
                REQUEST_TOTAL_DURATION_METRIC,
                REQUEST_TOTAL_DURATION_DESCRIPTION,
                total_duration,
                &tags,
            );
        });
    }

    pub(crate) fn request_queue_completed(&self, method: &'static str, duration: Duration) {
        self.with_inner(|inner| {
            inner.duration(
                REQUEST_QUEUE_DURATION_METRIC,
                REQUEST_QUEUE_DURATION_DESCRIPTION,
                duration,
                &[("method", method)],
            );
        });
    }

    #[cfg(unix)]
    pub(crate) fn shell_snapshot_captured(
        &self,
        duration: Duration,
        result: Result<(), &'static str>,
        // 对位 codex 39f4277087：捕获侧补充标签（purpose/attempt/shell/sandbox）
        capture_tags: &[(&str, &str)],
    ) {
        // 本地执行没有 exec-server 遥测归属方——优先显式配置的服务端 client，
        // 缺席时回退宿主全局 metrics client
        let Some(metrics) = self
            .inner
            .as_ref()
            .map(|inner| inner.metrics.clone())
            .or_else(nova_exec_server_otel::global)
        else {
            return;
        };
        let success = if result.is_ok() { "true" } else { "false" };
        let mut tags = vec![("version", "v2"), ("success", success)];
        tags.extend_from_slice(capture_tags);
        // 对位 codex 39f4277087：failure_reason 同时进直方图与计数（nova 旧序
        // 只进计数，本次对齐锚点）
        if let Err(failure_reason) = result {
            tags.push(("failure_reason", failure_reason));
        }
        let _ = metrics.record_duration(SHELL_SNAPSHOT_DURATION_METRIC, duration, &tags);
        let _ = metrics.counter(SHELL_SNAPSHOT_TOTAL_METRIC, /*inc*/ 1, &tags);
    }

    /// 每次符合条件的执行准备观测一次，不含 prewarm。
    /// `used` 表示选中回放，不代表恢复或执行成功。（对位 codex 588f616e8b）
    #[cfg(unix)]
    pub(crate) fn shell_snapshot_command(
        &self,
        wait: Duration,
        state: &'static str,
        outcome: &'static str,
    ) {
        // 与 shell_snapshot_captured 相同的 client 选取：显式服务端 client 优先，
        // 缺席时回退宿主全局 metrics client
        let Some(metrics) = self
            .inner
            .as_ref()
            .map(|inner| inner.metrics.clone())
            .or_else(nova_exec_server_otel::global)
        else {
            return;
        };
        let tags = [("version", "v2"), ("state", state), ("outcome", outcome)];
        let _ = metrics.counter(SHELL_SNAPSHOT_COMMAND_TOTAL_METRIC, /*inc*/ 1, &tags);
        let _ = metrics.record_duration(SHELL_SNAPSHOT_WAIT_METRIC, wait, &tags);
    }

    pub(crate) fn remote_registration_completed(&self, result: &'static str, duration: Duration) {
        self.with_inner(|inner| {
            let tags = [("result", result)];
            inner.counter(
                REMOTE_REGISTRATION_TOTAL_METRIC,
                "Total number of remote exec-server registration attempts.",
                &tags,
            );
            inner.duration(
                REMOTE_REGISTRATION_DURATION_METRIC,
                "Duration of remote exec-server registration attempts in seconds.",
                duration,
                &tags,
            );
        });
    }

    pub(crate) fn remote_rendezvous_completed(&self, result: &'static str, duration: Duration) {
        self.with_inner(|inner| {
            let tags = [("result", result)];
            inner.counter(
                REMOTE_RENDEZVOUS_TOTAL_METRIC,
                "Total number of remote exec-server rendezvous connection attempts.",
                &tags,
            );
            inner.duration(
                REMOTE_RENDEZVOUS_DURATION_METRIC,
                "Duration of remote exec-server rendezvous connection attempts in seconds.",
                duration,
                &tags,
            );
        });
    }

    pub(crate) fn remote_reconnect(&self, reason: &'static str) {
        self.with_inner(|inner| {
            inner.counter(
                REMOTE_RECONNECTS_TOTAL_METRIC,
                "Total number of remote exec-server reconnects.",
                &[("reason", reason)],
            );
        });
    }

    pub(crate) fn process_started(&self, process_id: &str) -> ProcessMetricGuard {
        self.with_inner(|inner| {
            inner.adjust_process_count(/*delta*/ 1);
        });
        let parent = nova_exec_server_otel::current_span_w3c_trace_context();
        // `parent:` 只接受本地 tracing span/ID，不接受 W3C 上下文。本地父级会把
        // 请求 span 挂到进程退出才关闭、延迟其导出。故用 `parent: None`，再在下面
        // 设置 W3C 父级——链接两个 span 而不留住请求 span。（对位 codex 39f4277087）
        let span = tracing::info_span!(
            parent: None,
            "nova.exec_server.process",
            otel.kind = "internal",
            process.id = process_id,
            result = tracing::field::Empty,
        );
        if let Some(parent) = parent {
            nova_exec_server_otel::set_parent_from_w3c_trace_context(&span, &parent);
        }
        ProcessMetricGuard {
            telemetry: self.clone(),
            span,
            started_at: Instant::now(),
            result: "unknown",
        }
    }

    fn process_finished(&self, result: &'static str, duration: Duration) {
        self.with_inner(|inner| {
            inner.adjust_process_count(/*delta*/ -1);
            inner.counter(
                PROCESSES_FINISHED_TOTAL_METRIC,
                PROCESSES_FINISHED_TOTAL_DESCRIPTION,
                &[("result", result)],
            );
            inner.duration(
                PROCESS_DURATION_METRIC,
                PROCESS_DURATION_DESCRIPTION,
                duration,
                &[("result", result)],
            );
        });
    }

    fn connection_finished(&self, transport: ConnectionTransport) {
        self.with_inner(|inner| {
            inner.adjust_connection_count(transport, /*delta*/ -1);
        });
    }

    fn with_inner(&self, emit: impl FnOnce(&ExecServerTelemetryInner)) {
        if let Some(inner) = &self.inner {
            emit(inner);
        }
    }
}

impl Drop for ConnectionMetricGuard {
    fn drop(&mut self) {
        self.telemetry.connection_finished(self.transport);
    }
}

impl ProcessMetricGuard {
    pub(crate) fn finish(mut self, result: &'static str) {
        self.result = result;
    }
}

impl Drop for ProcessMetricGuard {
    fn drop(&mut self) {
        self.span.record("result", self.result);
        self.telemetry
            .process_finished(self.result, self.started_at.elapsed());
    }
}

impl ExecServerTelemetryInner {
    fn active_counts(&self) -> std::sync::MutexGuard<'_, ActiveCounts> {
        // These are independent integer counts, so a panic cannot leave a cross-field invariant
        // half-updated. Recovering a poisoned lock preserves the last completed count update.
        self.active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn adjust_connection_count(&self, transport: ConnectionTransport, delta: i64) {
        let mut active = self.active_counts();
        let count = match transport {
            ConnectionTransport::Relay => &mut active.relay_connections,
            ConnectionTransport::Stdio => &mut active.stdio_connections,
            ConnectionTransport::WebSocket => &mut active.websocket_connections,
        };
        *count += delta;
    }

    fn adjust_process_count(&self, delta: i64) {
        let mut active = self.active_counts();
        active.processes += delta;
    }

    fn counter(&self, name: &str, description: &str, tags: &[(&str, &str)]) {
        if self
            .metrics
            .counter_with_description(name, description, /*inc*/ 1, tags)
            .is_err()
        {
            warn!(metric = name, "failed to emit exec-server counter");
        }
    }

    fn duration(&self, name: &str, description: &str, duration: Duration, tags: &[(&str, &str)]) {
        if self
            .metrics
            .record_duration_seconds_with_description(name, description, duration, tags)
            .is_err()
        {
            warn!(metric = name, "failed to emit exec-server duration");
        }
    }
}

fn register_active_gauges(metrics: &MetricsClient, active: &Arc<Mutex<ActiveCounts>>) {
    for transport in [
        ConnectionTransport::Relay,
        ConnectionTransport::Stdio,
        ConnectionTransport::WebSocket,
    ] {
        register_active_gauge(
            metrics,
            active,
            CONNECTIONS_ACTIVE_METRIC,
            CONNECTIONS_ACTIVE_DESCRIPTION,
            &[("transport", transport.metric_tag())],
            move |active| active.connections(transport),
        );
    }

    register_active_gauge(
        metrics,
        active,
        PROCESSES_ACTIVE_METRIC,
        PROCESSES_ACTIVE_DESCRIPTION,
        &[],
        |active| active.processes,
    );
}

fn register_active_gauge(
    metrics: &MetricsClient,
    active: &Arc<Mutex<ActiveCounts>>,
    name: &str,
    description: &str,
    tags: &[(&str, &str)],
    read: impl Fn(&ActiveCounts) -> i64 + Send + Sync + 'static,
) {
    let active = Arc::clone(active);
    if metrics
        .register_observable_gauge_with_description(
            name,
            description,
            move || {
                let active = active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                read(&active)
            },
            tags,
        )
        .is_err()
    {
        warn!(metric = name, "failed to register exec-server gauge");
    }
}
