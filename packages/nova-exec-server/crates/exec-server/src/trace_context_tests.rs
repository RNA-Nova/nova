//! 对位 codex 3d86e43b07 `exec-server/src/trace_context_tests.rs`（遥测锁与
//! traceparent 生成回归）。
use opentelemetry::trace::TracerProvider as _;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing_subscriber::prelude::*;

use super::*;

// 与 rpc.rs / client.rs 的遥测测试共用同一把全局锁（lib.rs
// TRACING_TEST_LOCK）——subscriber/callsite 缓存是进程级状态，私有锁无法
// 与其他遥测测试互斥（此前 trace_context_tests 用独立私有锁，形同虚设）。

#[test]
fn trace_headers_are_empty_without_an_active_w3c_span() {
    let _guard = crate::TRACING_TEST_LOCK.blocking_lock();
    assert!(current_trace_context_headers().is_empty());
    assert!(current_rendezvous_headers().is_empty());
}

#[test]
fn creates_traceparent_header_from_current_span() {
    let _guard = crate::TRACING_TEST_LOCK.blocking_lock();
    let provider = SdkTracerProvider::builder().build();
    let tracer = provider.tracer("exec-server-test");
    let subscriber =
        tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(tracer));
    let _guard = subscriber.set_default();
    tracing::callsite::rebuild_interest_cache();
    let span = tracing::info_span!("outbound-request");
    let _entered = span.enter();

    let headers = current_trace_context_headers();

    let traceparent = headers
        .get("traceparent")
        .expect("traceparent header")
        .to_str()
        .expect("valid traceparent header");
    assert!(traceparent.starts_with("00-"));
    assert_eq!(traceparent.len(), 55);
}
