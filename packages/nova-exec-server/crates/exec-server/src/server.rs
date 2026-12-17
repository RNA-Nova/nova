mod build_identity;
// build_id / BUILD_COMMIT 对位上游公共 build-info：CI 与集成测试（安装布局
// 场景）需要按同一算法构造期望 providerId。
pub use build_identity::BUILD_COMMIT;
pub use build_identity::build_id;
mod file_system_handler;
mod handler;
mod process_handler;
mod processor;
mod registry;
mod release_version;
mod request_dispatcher;
mod session_registry;
mod transport;

// 对位 codex 39f4277087：进程遥测 e2e（otel 导出面）
#[cfg(all(test, unix))]
#[path = "server/process_otel_tests.rs"]
mod process_otel_tests;

pub(crate) use handler::ExecServerHandler;
pub use processor::ConnectionProcessor;
pub use request_dispatcher::ConcurrentRequestLimit;
pub use request_dispatcher::RequestDispatchMode;
pub use transport::DEFAULT_LISTEN_URL;
pub use transport::ExecServerListenUrlParseError;

use crate::ExecServerRuntimePaths;
use crate::ExecServerTelemetry;
use nova_exec_server_http_client::HttpClientFactory;
use nova_exec_server_websocket_auth::WebsocketAuthSettings;

pub async fn run_main(
    listen_url: &str,
    runtime_paths: ExecServerRuntimePaths,
    http_client_factory: HttpClientFactory,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    run_main_with_telemetry(
        listen_url,
        runtime_paths,
        ExecServerTelemetry::default(),
        http_client_factory,
        RequestDispatchMode::Inline,
        WebsocketAuthSettings::default(),
    )
    .await
}

#[tracing::instrument(
    name = "nova.exec_server",
    skip_all,
    fields(otel.kind = "internal")
)]
pub async fn run_main_with_telemetry(
    listen_url: &str,
    runtime_paths: ExecServerRuntimePaths,
    telemetry: ExecServerTelemetry,
    http_client_factory: HttpClientFactory,
    request_dispatch_mode: RequestDispatchMode,
    websocket_auth: WebsocketAuthSettings,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // 对位 codex 39f4277087：接受连接前解析安装布局与构建身份（启动期缓存）
    build_identity::validate_install_context()?;
    std::sync::LazyLock::force(&build_identity::PROVIDER_ID);
    transport::run_transport(
        listen_url,
        runtime_paths,
        telemetry,
        http_client_factory,
        request_dispatch_mode,
        websocket_auth,
    )
    .await
}

#[cfg(test)]
mod tests {
    use nova_exec_server_http_client::HttpClientFactory;
    use nova_exec_server_http_client::OutboundProxyPolicy;
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_sdk::trace::InMemorySpanExporter;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::prelude::*;

    use super::run_main_with_telemetry;
    use crate::ExecServerRuntimePaths;
    use crate::ExecServerTelemetry;

    #[tokio::test]
    async fn telemetry_entrypoint_emits_root_span() {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder()
            .with_simple_exporter(exporter.clone())
            .build();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_opentelemetry::layer().with_tracer(provider.tracer("exec-server-test")));

        async {
            tracing::callsite::rebuild_interest_cache();
            run_main_with_telemetry(
                "invalid",
                ExecServerRuntimePaths::new(
                    std::env::current_exe().expect("current executable"),
                    /*nova_linux_sandbox_exe*/ None,
                )
                .expect("runtime paths"),
                ExecServerTelemetry::default(),
                HttpClientFactory::new(OutboundProxyPolicy::ReqwestDefault),
                super::RequestDispatchMode::Inline,
                nova_exec_server_websocket_auth::WebsocketAuthSettings::default(),
            )
            .await
            .expect_err("invalid listen URL should fail");
        }
        .with_subscriber(subscriber)
        .await;

        provider.force_flush().expect("flush traces");
        let spans = exporter.get_finished_spans().expect("span export");
        assert!(
            spans.iter().any(|span| span.name == "nova.exec_server"),
            "root exec-server span missing: {spans:?}"
        );
    }
}
