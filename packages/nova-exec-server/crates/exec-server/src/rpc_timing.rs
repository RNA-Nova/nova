//! 把 RPC 读取完成时间带回调用方，使计时保持在等待任务内。
//! （对位 codex 39f4277087 `rpc_timing.rs` 整文件移植；事件名/target 按
//! nova 映射改名）

use std::time::Instant;

use nova_exec_server_protocol::ProcessStartErrorData;
use serde::Deserialize;
use serde_json::Value;

use crate::protocol::EXEC_METHOD;
use crate::rpc::RpcCallError;

pub(crate) struct RpcCompletion {
    pub(crate) result: Result<Value, RpcCallError>,
    completed_at: Instant,
}

impl RpcCompletion {
    pub(crate) fn new(result: Result<Value, RpcCallError>) -> Self {
        Self {
            result,
            completed_at: Instant::now(),
        }
    }

    pub(crate) fn record_receipt(&self, method: &str) {
        // 对位 codex 0.172：process/start 失败时从 JSON-RPC data 反序列化
        // ProcessStartErrorData，遥测携带结构化启动错误类别。
        let (outcome, start_error_code, start_error_kind) = match &self.result {
            Ok(_) => ("success", None, None),
            Err(RpcCallError::Server(error)) if method == EXEC_METHOD => (
                "error",
                Some(error.code),
                error
                    .data
                    .as_ref()
                    .and_then(|data| ProcessStartErrorData::deserialize(data).ok()),
            ),
            Err(RpcCallError::Server(_)) => ("error", None, None),
            Err(
                RpcCallError::Closed
                | RpcCallError::Json(_)
                | RpcCallError::TimedOut { .. }
                | RpcCallError::PendingRequestLimitExceeded { .. },
            ) => return,
        };
        tracing::event!(
            name: "nova.exec_server.response_received",
            target: "nova_exec_server_otel.trace_safe",
            tracing::Level::INFO,
            event.name = "nova.exec_server.response_received",
            rpc.method = method,
            outcome,
            process.start_error_code = start_error_code,
            process.start_error_kind = start_error_kind.as_ref().map(tracing::field::debug),
            reader_to_caller_ns = i64::try_from(self.completed_at.elapsed().as_nanos())
                .unwrap_or(i64::MAX),
        );
    }
}
