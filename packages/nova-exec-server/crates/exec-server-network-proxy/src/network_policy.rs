//! 网络策略评估与审计事件（移植自 codex network-proxy `network_policy.rs`）。
//!
//! 策略类型本体（`NetworkProtocol` / `NetworkPolicyRequest` / `NetworkDecision` /
//! `NetworkPolicyDecider` 等）定义在 crate 根 lib.rs（线上类型的家），本模块承载行为。
//!
//! 适配点：
//! - `NetworkProxyAuditMetadata` 线上形状只有 `conversation_id` / `turn_id` 两个字段
//!   （codex 端为九个——codex 产品账户面词汇，nova executor 无该产品面，刻意收窄）；
//!   审计事件经 `process_log_metadata` / `launch_span_context` 另发 launch.trace_id /
//!   launch.span_id / tool.call_id / executor.{environment_id,registration_id}
//!   （对位 codex 39f4277087，逐字段理由见 `emit_policy_audit_event` 内注释）。
//! - `NetworkPolicyRequest` 无 codex 端 `disconnect` 字段（`request_disconnect.rs`
//!   第一期未移植）；`cancellation` 词汇已备（request_cancellation.rs），
//!   字段接线归 exec-server 批次（见 lib.rs 裁点）。
//! - 遥测 target / 事件名按 nova 命名规则改为 `nova_exec_server_otel.network_proxy` /
//!   `nova.network_proxy.policy_decision`（锚点为 `codex_otel.network_proxy` /
//!   `codex.network_proxy.policy_decision`；nova 遥测契约自成体系，不沿用 codex 前缀）。

use crate::NetworkDecision;
use crate::NetworkDecisionSource;
use crate::NetworkPolicyDecider;
use crate::NetworkPolicyRequest;
use crate::NetworkProtocol;
use crate::runtime::HostAuthorization;
use crate::runtime::HostBlockDecision;
use crate::runtime::HostBlockReason;
use crate::runtime::NetworkProxyState;
use anyhow::Result;
use chrono::SecondsFormat;
use chrono::Utc;
use std::sync::Arc;

const AUDIT_TARGET: &str = "nova_exec_server_otel.network_proxy";
const POLICY_DECISION_EVENT_NAME: &str = "nova.network_proxy.policy_decision";
const POLICY_SCOPE_DOMAIN: &str = "domain";
const POLICY_SCOPE_NON_DOMAIN: &str = "non_domain";
const POLICY_DECISION_ALLOW: &str = "allow";
const POLICY_DECISION_DENY: &str = "deny";
const POLICY_REASON_ALLOW: &str = "allow";
const DEFAULT_METHOD: &str = "none";
const DEFAULT_CLIENT_ADDRESS: &str = "unknown";

/// 一次完成的网络策略审计决策，不含租户或会话身份。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkPolicyAuditEvent {
    pub timestamp: String,
    pub scope: String,
    pub decision: String,
    pub source: String,
    pub reason: String,
    pub protocol: NetworkProtocol,
    pub host: String,
    pub port: u16,
    pub method: Option<String>,
    pub client: Option<String>,
    pub policy_override: bool,
}

/// 观察最终的网络策略决策，不拖延也不改变执行。
///
/// 实现必须立即返回，并把通知投递视为尽力而为。
pub type NetworkPolicyAuditObserver = Arc<dyn Fn(NetworkPolicyAuditEvent) + Send + Sync + 'static>;

pub(crate) struct BlockDecisionAuditEventArgs<'a> {
    pub source: NetworkDecisionSource,
    pub reason: &'a str,
    pub protocol: NetworkProtocol,
    pub server_address: &'a str,
    pub server_port: u16,
    pub method: Option<&'a str>,
    pub client_addr: Option<&'a str>,
}

pub(crate) fn emit_block_decision_audit_event(
    state: &NetworkProxyState,
    args: BlockDecisionAuditEventArgs<'_>,
) {
    emit_non_domain_policy_decision_audit_event(state, args, POLICY_DECISION_DENY);
}

pub(crate) fn emit_allow_decision_audit_event(
    state: &NetworkProxyState,
    args: BlockDecisionAuditEventArgs<'_>,
) {
    emit_non_domain_policy_decision_audit_event(state, args, POLICY_DECISION_ALLOW);
}

fn emit_non_domain_policy_decision_audit_event(
    state: &NetworkProxyState,
    args: BlockDecisionAuditEventArgs<'_>,
    decision: &'static str,
) {
    let execution_id = state.execution_id();
    emit_policy_audit_event(
        state,
        PolicyAuditEventArgs {
            scope: POLICY_SCOPE_NON_DOMAIN,
            decision,
            source: args.source.as_str(),
            reason: args.reason,
            protocol: args.protocol,
            server_address: args.server_address,
            server_port: args.server_port,
            method: args.method,
            client_addr: args.client_addr,
            execution_id: execution_id.as_deref(),
            policy_override: false,
        },
    );
}

struct PolicyAuditEventArgs<'a> {
    scope: &'static str,
    decision: &'a str,
    source: &'a str,
    reason: &'a str,
    protocol: NetworkProtocol,
    server_address: &'a str,
    server_port: u16,
    method: Option<&'a str>,
    client_addr: Option<&'a str>,
    execution_id: Option<&'a str>,
    policy_override: bool,
}

fn emit_policy_audit_event(state: &NetworkProxyState, args: PolicyAuditEventArgs<'_>) {
    let metadata = state.audit_metadata();
    // 对位 codex 39f4277087：进程日志元数据（启动期捕获）优先于线上审计元数据。
    let process_log_metadata = &state.process_log_metadata;
    let conversation_id = process_log_metadata
        .thread_id
        .as_deref()
        .or(metadata.conversation_id.as_deref());
    let timestamp = audit_timestamp();
    let launch_trace_id = state
        .launch_span_context
        .as_ref()
        .map(|context| context.trace_id().to_string());
    let launch_span_id = state
        .launch_span_context
        .as_ref()
        .map(|context| context.span_id().to_string());
    let executor_identity = process_log_metadata.executor_identity.as_ref();
    // 审计事件字段对照锚点逐字段说明（nova 线上 NetworkProxyAuditMetadata 收窄为
    // conversation_id/turn_id，故锚点的以下字段无来源、不发出）：
    //   app.version / auth_mode / originator / user.account_id / user.email /
    //   terminal.type / model / slug —— 均为 codex 产品账户面词汇，nova executor
    //   无该产品面（协议不含这些键），收窄是刻意的线上形状决策，非漏移植。
    // launch.trace_id / launch.span_id / tool.call_id / executor.environment_id /
    // executor.registration_id 随本批 process_log_metadata + launch_span_context 恢复。
    tracing::event!(
        target: AUDIT_TARGET,
        tracing::Level::INFO,
        event.name = POLICY_DECISION_EVENT_NAME,
        event.timestamp = %timestamp,
        launch.trace_id = launch_trace_id.as_deref(),
        launch.span_id = launch_span_id.as_deref(),
        conversation.id = conversation_id,
        tool.call_id = process_log_metadata.tool_call_id.as_deref(),
        executor.environment_id = executor_identity.map(|identity| identity.environment_id.as_str()),
        executor.registration_id = executor_identity.map(|identity| identity.registration_id.as_str()),
        turn.id = metadata.turn_id.as_deref(),
        network.policy.scope = args.scope,
        network.policy.decision = args.decision,
        network.policy.source = args.source,
        network.policy.reason = args.reason,
        network.transport.protocol = args.protocol.as_policy_protocol(),
        server.address = args.server_address,
        server.port = args.server_port,
        http.request.method = args.method.unwrap_or(DEFAULT_METHOD),
        client.address = args.client_addr.unwrap_or(DEFAULT_CLIENT_ADDRESS),
        execution.id = args.execution_id,
        network.policy.override = args.policy_override,
    );
    if let Some(observer) = &state.policy_audit_observer {
        observer(NetworkPolicyAuditEvent {
            timestamp,
            scope: args.scope.to_string(),
            decision: args.decision.to_string(),
            source: args.source.to_string(),
            reason: args.reason.to_string(),
            protocol: args.protocol,
            host: args.server_address.to_string(),
            port: args.server_port,
            method: args.method.map(str::to_string),
            client: args.client_addr.map(str::to_string),
            policy_override: args.policy_override,
        });
    }
}

fn audit_timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// 判定一次网络请求是否放行。
///
/// 如果提供了 `command` 或 `exec_policy_hint`，调用方可以把 exec-policy 批准映射为
/// 网络访问（例如对匹配已批准前缀如 `curl *` 的命令放行全部请求）。
///
/// 注：`NetworkPolicyDecider` trait 与 `NetworkDecision` 的构造器在 crate 根定义。
pub(crate) async fn evaluate_host_policy(
    state: &NetworkProxyState,
    decider: Option<&Arc<dyn NetworkPolicyDecider>>,
    request: &NetworkPolicyRequest,
) -> Result<NetworkDecision> {
    evaluate_host_policy_for_dial(state, decider, request, /*dial*/ None).await
}

pub(crate) async fn evaluate_host_policy_for_dial(
    state: &NetworkProxyState,
    decider: Option<&Arc<dyn NetworkPolicyDecider>>,
    request: &NetworkPolicyRequest,
    dial: Option<(
        &rama_net::address::HostWithPort,
        &mut rama_core::extensions::Extensions,
    )>,
) -> Result<NetworkDecision> {
    let execution_id = state.execution_id();
    let host_decision = state.host_blocked(&request.host, request.port).await?;
    let (decision, policy_override) = match host_decision {
        HostBlockDecision::Allowed => (NetworkDecision::Allow, false),
        HostBlockDecision::Blocked(HostBlockReason::NotAllowed) => {
            if let Some(decider) = decider {
                let mut attributed_request = request.clone();
                if attributed_request.environment_id.is_none()
                    && let Some(environment_id) = state.environment_id()
                {
                    attributed_request.environment_id = Some(environment_id.to_string());
                }
                attributed_request.execution_id = execution_id.clone();
                let mut decider_decision =
                    map_decider_decision(decider.decide(attributed_request).await);
                // 对位 codex 37eaae6eeb：审批授权 DNS 解析，但不能绕过私网地址或显式
                // deny 基线策略；decider 判 Allow 后以 Approved 复查一次。
                if matches!(decider_decision, NetworkDecision::Allow)
                    && let HostBlockDecision::Blocked(reason) = state
                        .host_blocked_with_local_binding(
                            &request.host,
                            request.port,
                            /*allow_local_binding*/ None,
                            HostAuthorization::Approved,
                        )
                        .await?
                {
                    decider_decision = NetworkDecision::deny_with_source(
                        reason.as_str(),
                        NetworkDecisionSource::BaselinePolicy,
                    );
                }
                let policy_override = matches!(decider_decision, NetworkDecision::Allow);
                (decider_decision, policy_override)
            } else {
                (
                    NetworkDecision::deny_with_source(
                        HostBlockReason::NotAllowed.as_str(),
                        NetworkDecisionSource::BaselinePolicy,
                    ),
                    false,
                )
            }
        }
        HostBlockDecision::Blocked(reason) => (
            NetworkDecision::deny_with_source(
                reason.as_str(),
                NetworkDecisionSource::BaselinePolicy,
            ),
            false,
        ),
    };

    let (policy_decision, source, reason) = match &decision {
        NetworkDecision::Allow => (
            POLICY_DECISION_ALLOW,
            if policy_override {
                NetworkDecisionSource::Decider
            } else {
                NetworkDecisionSource::BaselinePolicy
            },
            if policy_override {
                HostBlockReason::NotAllowed.as_str()
            } else {
                POLICY_REASON_ALLOW
            },
        ),
        NetworkDecision::Deny {
            reason,
            source,
            decision,
        } => (decision.as_str(), *source, reason.as_str()),
    };

    emit_policy_audit_event(
        state,
        PolicyAuditEventArgs {
            scope: POLICY_SCOPE_DOMAIN,
            decision: policy_decision,
            source: source.as_str(),
            reason,
            protocol: request.protocol,
            server_address: request.host.as_str(),
            server_port: request.port,
            method: request.method.as_deref(),
            client_addr: request.client_addr.as_deref(),
            execution_id: execution_id.as_deref(),
            policy_override,
        },
    );

    if let Some((target, extensions)) = dial
        && matches!(decision, NetworkDecision::Allow)
    {
        let authorization = if policy_override {
            HostAuthorization::Approved
        } else {
            HostAuthorization::RequireAllowlist
        };
        extensions.insert(crate::connect_policy::DialPolicy::new(
            target,
            authorization,
            request,
        ));
    }
    Ok(decision)
}

fn map_decider_decision(decision: NetworkDecision) -> NetworkDecision {
    match decision {
        NetworkDecision::Allow => NetworkDecision::Allow,
        NetworkDecision::Deny {
            reason, decision, ..
        } => NetworkDecision::Deny {
            reason,
            source: NetworkDecisionSource::Decider,
            decision,
        },
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) const POLICY_DECISION_EVENT_NAME: &str = super::POLICY_DECISION_EVENT_NAME;

    use std::collections::BTreeMap;
    use std::fmt;
    use std::future::Future;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    use tracing::Event;
    use tracing::Id;
    use tracing::Metadata;
    use tracing::Subscriber;
    use tracing::field::Field;
    use tracing::field::Visit;
    use tracing::instrument::WithSubscriber;
    use tracing::span::Attributes;
    use tracing::span::Record;
    use tracing::subscriber::Interest;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct CapturedEvent {
        pub target: String,
        pub fields: BTreeMap<String, String>,
    }

    impl CapturedEvent {
        pub fn field(&self, name: &str) -> Option<&str> {
            self.fields.get(name).map(String::as_str)
        }
    }

    #[derive(Clone, Default)]
    struct EventCollector {
        events: Arc<Mutex<Vec<CapturedEvent>>>,
        next_span_id: Arc<AtomicU64>,
    }

    impl EventCollector {
        fn events(&self) -> Vec<CapturedEvent> {
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        }
    }

    impl Subscriber for EventCollector {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn register_callsite(&self, _metadata: &'static Metadata<'static>) -> Interest {
            Interest::always()
        }

        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::TRACE)
        }

        fn new_span(&self, _span: &Attributes<'_>) -> Id {
            Id::from_u64(self.next_span_id.fetch_add(1, Ordering::Relaxed) + 1)
        }

        fn record(&self, _span: &Id, _values: &Record<'_>) {}

        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

        fn event(&self, event: &Event<'_>) {
            let mut visitor = FieldVisitor::default();
            event.record(&mut visitor);
            self.events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(CapturedEvent {
                    target: event.metadata().target().to_string(),
                    fields: visitor.fields,
                });
        }

        fn enter(&self, _span: &Id) {}

        fn exit(&self, _span: &Id) {}
    }

    #[derive(Default)]
    struct FieldVisitor {
        fields: BTreeMap<String, String>,
    }

    impl FieldVisitor {
        fn insert(&mut self, field: &Field, value: impl Into<String>) {
            self.fields.insert(field.name().to_string(), value.into());
        }
    }

    impl Visit for FieldVisitor {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.insert(field, value);
        }

        fn record_bool(&mut self, field: &Field, value: bool) {
            self.insert(field, value.to_string());
        }

        fn record_i64(&mut self, field: &Field, value: i64) {
            self.insert(field, value.to_string());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.insert(field, value.to_string());
        }

        fn record_i128(&mut self, field: &Field, value: i128) {
            self.insert(field, value.to_string());
        }

        fn record_u128(&mut self, field: &Field, value: u128) {
            self.insert(field, value.to_string());
        }

        fn record_f64(&mut self, field: &Field, value: f64) {
            self.insert(field, value.to_string());
        }

        fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
            self.insert(field, value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
            self.insert(field, format!("{value:?}"));
        }
    }

    pub(crate) async fn capture_events<F, Fut, T>(f: F) -> (T, Vec<CapturedEvent>)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let collector = EventCollector::default();
        // 让 tracing 离开单 subscriber 快速路径：否则无 subscriber 的并发测试
        // 可能把该 callsite 缓存为 disabled。
        let _interest_dispatch = tracing::Dispatch::new(collector.clone());
        let output = async {
            tracing::callsite::rebuild_interest_cache();
            f().await
        }
        .with_subscriber(collector.clone())
        .await;
        let events = collector.events();
        (output, events)
    }

    pub(crate) fn find_event_by_name<'a>(
        events: &'a [CapturedEvent],
        event_name: &str,
    ) -> Option<&'a CapturedEvent> {
        events
            .iter()
            .find(|event| event.field("event.name") == Some(event_name))
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::capture_events;
    use super::test_support::find_event_by_name;
    use super::*;
    use crate::NetworkMode;
    use crate::NetworkPolicyDecision;
    use crate::NetworkPolicyRequestArgs;
    use crate::NetworkProxyAuditMetadata;
    use crate::NetworkProxyConfig;
    use crate::reasons::REASON_DENIED;
    use crate::reasons::REASON_METHOD_NOT_ALLOWED;
    use crate::reasons::REASON_NOT_ALLOWED;
    use crate::reasons::REASON_NOT_ALLOWED_LOCAL;
    use crate::runtime::ConfigReloader;
    use crate::runtime::ConfigReloaderFuture;
    use crate::runtime::ConfigState;
    use crate::state::NetworkProxyConstraints;
    use crate::state::build_config_state;
    use crate::state::network_proxy_state_for_policy;
    use pretty_assertions::assert_eq;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    // 对位 codex 39f4277087：旧拆分事件名负断言（命名随 nova.network_proxy.* 映射）。
    const LEGACY_DOMAIN_POLICY_DECISION_EVENT_NAME: &str =
        "nova.network_proxy.domain_policy_decision";
    const LEGACY_BLOCK_DECISION_EVENT_NAME: &str = "nova.network_proxy.block_decision";

    #[derive(Clone)]
    struct StaticReloader {
        state: ConfigState,
    }

    impl ConfigReloader for StaticReloader {
        fn maybe_reload(&self) -> ConfigReloaderFuture<'_, Option<ConfigState>> {
            Box::pin(async { Ok(None) })
        }

        fn reload_now(&self) -> ConfigReloaderFuture<'_, ConfigState> {
            Box::pin(async { Ok(self.state.clone()) })
        }

        fn source_label(&self) -> String {
            "static test reloader".to_string()
        }
    }

    fn state_with_metadata(metadata: NetworkProxyAuditMetadata) -> NetworkProxyState {
        let network = NetworkProxyConfig {
            enabled: true,
            mode: NetworkMode::Proxy,
            ..NetworkProxyConfig::default()
        };
        let config = network;
        let state = build_config_state(
            config,
            NetworkProxyConstraints::default(),
            crate::Platform::native(),
        )
        .unwrap();
        let reloader = Arc::new(StaticReloader {
            state: state.clone(),
        });
        NetworkProxyState::with_reloader_and_audit_metadata(
            state,
            reloader,
            metadata,
            crate::LocalBindingPolicy::DefaultFalse,
        )
    }

    fn is_rfc3339_utc_millis(timestamp: &str) -> bool {
        let bytes = timestamp.as_bytes();
        if bytes.len() != 24 {
            return false;
        }
        bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes[10] == b'T'
            && bytes[13] == b':'
            && bytes[16] == b':'
            && bytes[19] == b'.'
            && bytes[23] == b'Z'
            && bytes.iter().enumerate().all(|(idx, value)| match idx {
                4 | 7 | 10 | 13 | 16 | 19 | 23 => true,
                _ => value.is_ascii_digit(),
            })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn policy_audit_observer_receives_domain_and_non_domain_decisions() {
        let mut state = network_proxy_state_for_policy(NetworkProxyConfig::default());
        let (captured_tx, captured_rx) = std::sync::mpsc::channel();
        state.set_policy_audit_observer(Arc::new(move |event| {
            captured_tx
                .send(event)
                .expect("observer should capture the policy decision");
        }));
        let decider: Arc<dyn NetworkPolicyDecider> =
            Arc::new(|_request| async { NetworkDecision::Allow });
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "example.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: None,
            command: None,
            exec_policy_hint: None,
        });
        evaluate_host_policy(&state, Some(&decider), &request)
            .await
            .expect("evaluate domain policy");
        emit_block_decision_audit_event(
            &state,
            BlockDecisionAuditEventArgs {
                source: NetworkDecisionSource::ModeGuard,
                reason: REASON_METHOD_NOT_ALLOWED,
                protocol: NetworkProtocol::Http,
                server_address: "unix-socket",
                server_port: 0,
                method: Some("POST"),
                client_addr: None,
            },
        );

        let events: Vec<_> = captured_rx.try_iter().collect();
        assert_eq!(
            events
                .iter()
                .map(|event| (event.scope.as_str(), event.decision.as_str()))
                .collect::<Vec<_>>(),
            vec![("domain", "allow"), ("non_domain", "deny")]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_emits_domain_event_for_decider_allow_override() {
        let state = network_proxy_state_for_policy(NetworkProxyConfig::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let decider: Arc<dyn NetworkPolicyDecider> = Arc::new({
            let calls = calls.clone();
            move |_req| {
                calls.fetch_add(1, Ordering::SeqCst);
                // 默认策略全拒；decider 仅在 not_allowed 时被咨询，可覆盖该决策。
                async { NetworkDecision::Allow }
            }
        });

        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "example.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: None,
            command: None,
            exec_policy_hint: None,
        });

        let (decision, events) = capture_events(|| async {
            evaluate_host_policy(&state, Some(&decider), &request)
                .await
                .unwrap()
        })
        .await;
        assert_eq!(decision, NetworkDecision::Allow);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
            .expect("expected policy decision audit event");
        assert_eq!(event.target, AUDIT_TARGET);
        assert!(event.target.starts_with("nova_exec_server_otel."));
        assert_eq!(
            event.field("network.policy.scope"),
            Some(POLICY_SCOPE_DOMAIN)
        );
        assert_eq!(event.field("network.policy.decision"), Some("allow"));
        assert_eq!(event.field("network.policy.source"), Some("decider"));
        assert_eq!(
            event.field("network.policy.reason"),
            Some(REASON_NOT_ALLOWED)
        );
        assert_eq!(event.field("network.transport.protocol"), Some("http"));
        assert_eq!(event.field("server.address"), Some("example.com"));
        assert_eq!(event.field("server.port"), Some("80"));
        assert_eq!(event.field("http.request.method"), Some(DEFAULT_METHOD));
        assert_eq!(event.field("client.address"), Some(DEFAULT_CLIENT_ADDRESS));
        assert_eq!(event.field("network.policy.override"), Some("true"));
        let timestamp = event
            .field("event.timestamp")
            .expect("event timestamp should be present");
        assert!(is_rfc3339_utc_millis(timestamp));
        assert_eq!(
            find_event_by_name(&events, LEGACY_DOMAIN_POLICY_DECISION_EVENT_NAME),
            None
        );
        assert_eq!(
            find_event_by_name(&events, LEGACY_BLOCK_DECISION_EVENT_NAME),
            None
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_emits_execution_id_for_baseline_allow() {
        let state = network_proxy_state_for_policy({
            let mut network = NetworkProxyConfig::default();
            network.set_allowed_domains(vec!["example.com".to_string()]);
            network
        });
        state.register_execution("token-baseline-allow", "local", "execution-baseline-allow");
        let state = state
            .for_execution_token("token-baseline-allow")
            .expect("expected registered execution");
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "example.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: None,
            command: None,
            exec_policy_hint: None,
        });

        let (decision, events) = capture_events(|| async {
            evaluate_host_policy(&state, /*decider*/ None, &request)
                .await
                .unwrap()
        })
        .await;
        assert_eq!(decision, NetworkDecision::Allow);

        let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
            .expect("expected policy decision audit event");
        assert_eq!(event.field("network.policy.decision"), Some("allow"));
        assert_eq!(
            event.field("execution.id"),
            Some("execution-baseline-allow")
        );
        assert_ne!(event.field("execution.id"), Some("token-baseline-allow"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_emits_domain_event_for_baseline_deny() {
        let state = network_proxy_state_for_policy({
            let mut network = NetworkProxyConfig::default();
            network.set_allowed_domains(vec!["example.com".to_string()]);
            network.set_denied_domains(vec!["blocked.com".to_string()]);
            network
        });
        state.register_execution("token-baseline-deny", "local", "execution-baseline-deny");
        let state = state
            .for_execution_token("token-baseline-deny")
            .expect("expected registered execution");
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "blocked.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: Some("127.0.0.1:1234".to_string()),
            method: Some("GET".to_string()),
            command: None,
            exec_policy_hint: None,
        });

        let (decision, events) = capture_events(|| async {
            evaluate_host_policy(&state, /*decider*/ None, &request)
                .await
                .unwrap()
        })
        .await;
        assert_eq!(
            decision,
            NetworkDecision::Deny {
                reason: REASON_DENIED.to_string(),
                source: NetworkDecisionSource::BaselinePolicy,
                decision: NetworkPolicyDecision::Deny,
            }
        );

        let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
            .expect("expected policy decision audit event");
        assert_eq!(event.field("network.policy.decision"), Some("deny"));
        assert_eq!(
            event.field("network.policy.source"),
            Some("baseline_policy")
        );
        assert_eq!(event.field("network.policy.reason"), Some(REASON_DENIED));
        assert_eq!(event.field("network.policy.override"), Some("false"));
        assert_eq!(event.field("http.request.method"), Some("GET"));
        assert_eq!(event.field("client.address"), Some("127.0.0.1:1234"));
        assert_eq!(event.field("execution.id"), Some("execution-baseline-deny"));
        assert_ne!(event.field("execution.id"), Some("token-baseline-deny"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_emits_domain_event_for_decider_ask() {
        let state = network_proxy_state_for_policy(NetworkProxyConfig::default());
        let decider: Arc<dyn NetworkPolicyDecider> =
            Arc::new(|_req| async { NetworkDecision::ask(REASON_NOT_ALLOWED) });
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "example.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: Some("GET".to_string()),
            command: None,
            exec_policy_hint: None,
        });

        let (decision, events) = capture_events(|| async {
            evaluate_host_policy(&state, Some(&decider), &request)
                .await
                .unwrap()
        })
        .await;
        assert_eq!(
            decision,
            NetworkDecision::Deny {
                reason: REASON_NOT_ALLOWED.to_string(),
                source: NetworkDecisionSource::Decider,
                decision: NetworkPolicyDecision::Ask,
            }
        );

        let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
            .expect("expected policy decision audit event");
        assert_eq!(event.field("network.policy.decision"), Some("ask"));
        assert_eq!(event.field("network.policy.source"), Some("decider"));
        assert_eq!(
            event.field("network.policy.reason"),
            Some(REASON_NOT_ALLOWED)
        );
        assert_eq!(event.field("network.policy.override"), Some("false"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_emits_metadata_fields() {
        // 适配（对位 codex 39f4277087 同名测试）：nova 线上 metadata 只有
        // conversation_id / turn_id 两个字段；thread_id 覆盖优先级与 tool.call_id /
        // executor 身份断言照锚点保留，codex 产品面字段（app.version 等八个）无来源不断言。
        let metadata = NetworkProxyAuditMetadata {
            conversation_id: Some("conversation-1".to_string()),
            turn_id: Some("turn-1".to_string()),
        };
        let mut state = state_with_metadata(metadata);
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "example.com".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: Some("GET".to_string()),
            command: None,
            exec_policy_hint: None,
        });

        for (thread_id, expected_conversation_id) in [
            (None, "conversation-1"),
            (Some("process-thread-1"), "process-thread-1"),
            (None, "conversation-1"),
        ] {
            state.set_process_log_metadata(crate::NetworkProxyProcessLogMetadata {
                thread_id: thread_id.map(str::to_string),
                tool_call_id: Some("call-1".to_string()),
                executor_identity: Some(crate::ExecutorLogIdentity {
                    environment_id: "environment-1".to_string(),
                    registration_id: "registration-1".to_string(),
                }),
            });
            let (_decision, events) = capture_events(|| async {
                evaluate_host_policy(&state, /*decider*/ None, &request)
                    .await
                    .unwrap()
            })
            .await;

            let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
                .expect("expected policy decision audit event");
            assert_eq!(
                event.field("conversation.id"),
                Some(expected_conversation_id)
            );
            assert_eq!(event.field("tool.call_id"), Some("call-1"));
            assert_eq!(
                event.field("executor.environment_id"),
                Some("environment-1")
            );
            assert_eq!(
                event.field("executor.registration_id"),
                Some("registration-1")
            );
            assert_eq!(event.field("turn.id"), Some("turn-1"));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn emit_block_decision_audit_event_emits_non_domain_event() {
        let state = network_proxy_state_for_policy(NetworkProxyConfig::default());

        let (_, events) = capture_events(|| async {
            emit_block_decision_audit_event(
                &state,
                BlockDecisionAuditEventArgs {
                    source: NetworkDecisionSource::ModeGuard,
                    reason: REASON_METHOD_NOT_ALLOWED,
                    protocol: NetworkProtocol::Http,
                    server_address: "unix-socket",
                    server_port: 0,
                    method: Some("POST"),
                    client_addr: None,
                },
            );
        })
        .await;

        let event = find_event_by_name(&events, POLICY_DECISION_EVENT_NAME)
            .expect("expected policy decision audit event");
        assert_eq!(event.target, AUDIT_TARGET);
        assert_eq!(
            event.field("network.policy.scope"),
            Some(POLICY_SCOPE_NON_DOMAIN)
        );
        assert_eq!(
            event.field("network.policy.decision"),
            Some(POLICY_DECISION_DENY)
        );
        assert_eq!(event.field("network.policy.source"), Some("mode_guard"));
        assert_eq!(
            event.field("network.policy.reason"),
            Some(REASON_METHOD_NOT_ALLOWED)
        );
        assert_eq!(event.field("network.transport.protocol"), Some("http"));
        assert_eq!(event.field("server.address"), Some("unix-socket"));
        assert_eq!(event.field("server.port"), Some("0"));
        assert_eq!(event.field("http.request.method"), Some("POST"));
        assert_eq!(event.field("client.address"), Some(DEFAULT_CLIENT_ADDRESS));
        assert_eq!(event.field("network.policy.override"), Some("false"));
        assert_eq!(
            find_event_by_name(&events, LEGACY_BLOCK_DECISION_EVENT_NAME),
            None
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn evaluate_host_policy_still_denies_not_allowed_local_without_decider_override() {
        let state = network_proxy_state_for_policy({
            let mut network = NetworkProxyConfig::default();
            network.set_allowed_domains(vec!["example.com".to_string()]);
            network.allow_local_binding = Some(false);
            network
        });
        let request = NetworkPolicyRequest::new(NetworkPolicyRequestArgs {
            protocol: NetworkProtocol::Http,
            host: "127.0.0.1".to_string(),
            port: 80,
            environment_id: None,
            client_addr: None,
            method: Some("GET".to_string()),
            command: None,
            exec_policy_hint: None,
        });

        let decision = evaluate_host_policy(&state, /*decider*/ None, &request)
            .await
            .unwrap();
        assert_eq!(
            decision,
            NetworkDecision::Deny {
                reason: REASON_NOT_ALLOWED_LOCAL.to_string(),
                source: NetworkDecisionSource::BaselinePolicy,
                decision: NetworkPolicyDecision::Deny,
            }
        );
    }

    #[test]
    fn ask_uses_decider_source_and_ask_decision() {
        assert_eq!(
            NetworkDecision::ask(REASON_NOT_ALLOWED),
            NetworkDecision::Deny {
                reason: REASON_NOT_ALLOWED.to_string(),
                source: NetworkDecisionSource::Decider,
                decision: NetworkPolicyDecision::Ask,
            }
        );
    }
}
