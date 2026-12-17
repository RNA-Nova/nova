//! 移植自 codex network-proxy `remote_config_tests.rs`，按 nova 线上形状适配：
//! - `NetworkMode::Limited` → `NetworkMode::None`（nova 只有 None|Proxy）；
//! - `mitm_hooks` 为 `Vec<String>`；
//! - `NetworkProxyAuditMetadata` 只有 `conversation_id` / `turn_id`。

use pretty_assertions::assert_eq;

use std::sync::Arc;

use crate::LocalBindingPolicy::DefaultFalse;
use crate::NetworkMode;
use crate::NetworkProxy;
use crate::NetworkProxyAuditMetadata;
use crate::NetworkProxyConfig;
use crate::NetworkProxyState;
use crate::RemoteNetworkProxyConfig;
use crate::RemoteNetworkProxyLaunchConfig;

/// 对位 codex 39f4277087 `remote_config_tests.rs`
/// `optional_socket_policy_preserves_input_and_resolves_at_remote_boundary`：
/// 钉住 `set_allow_unix_sockets(Vec::new())` 的三态语义——Some(空清单) 必须
/// 原样序列化/往返（`None` = 未设上限，空清单 = 限制性上限），并在远程边界
/// 归一。键名按 nova 线上形状适配：camelCase（`unixSockets` /
/// `dangerouslyAllowAllUnixSockets`），空 Vec entries 序列化为 `{"entries":[]}`。
#[test]
fn optional_socket_policy_preserves_input_and_resolves_at_remote_boundary() {
    for allow_all in [None, Some(false), Some(true)] {
        let mut config = NetworkProxyConfig {
            dangerously_allow_all_unix_sockets: allow_all,
            ..NetworkProxyConfig::default()
        };
        config.set_allow_unix_sockets(Vec::new());
        let serialized = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(
            serialized.get("dangerouslyAllowAllUnixSockets"),
            allow_all.map(serde_json::Value::Bool).as_ref()
        );
        assert_eq!(
            serialized["unixSockets"],
            serde_json::json!({"entries": []})
        );
        assert_eq!(
            serde_json::from_value::<NetworkProxyConfig>(serialized).expect("deserialize config"),
            config
        );

        let remote = RemoteNetworkProxyConfig::from_effective_config(&config)
            .expect("supported remote config");
        assert_eq!(
            remote.dangerously_allow_all_unix_sockets,
            allow_all.unwrap_or(false)
        );
        config.dangerously_allow_all_unix_sockets = Some(allow_all.unwrap_or(false));
        config.allow_local_binding = Some(false);
        assert_eq!(remote.into_network_proxy_config(), config);
    }
}

/// 对位锚点 `round_trip_preserves_supported_effective_settings`；凭证经纪用例随裁点排除。
#[tokio::test]
async fn round_trip_preserves_supported_effective_settings() {
    for (executor_os, socket) in [
        (crate::Platform::Linux, "/var/run/example.sock"),
        (crate::Platform::Macos, "/var/run/example.sock"),
        (crate::Platform::Windows, r"C:\example.sock"),
        (crate::Platform::Unknown, r"C:\example.sock"),
    ] {
        let mut config = NetworkProxyConfig {
            enabled: true,
            enable_socks5: false,
            enable_socks5_udp: false,
            allow_upstream_proxy: false,
            dangerously_allow_all_unix_sockets: Some(true),
            mode: NetworkMode::None,
            allow_local_binding: Some(true),
            review_domains: vec!["review.example.com".to_string()],
            ..NetworkProxyConfig::default()
        };
        config.set_allowed_domains(vec!["example.com".into()]);
        config.set_denied_domains(vec!["blocked.example.com".into()]);
        config.set_allow_unix_sockets(vec![socket.into()]);

        let remote = RemoteNetworkProxyConfig::from_effective_config(&config)
            .expect("supported remote config");
        let wire = serde_json::to_value(&remote).expect("serialize remote config");
        assert_eq!(
            serde_json::from_value::<RemoteNetworkProxyConfig>(wire)
                .expect("deserialize remote config"),
            remote
        );
        let round_trip = remote.clone().into_network_proxy_config();

        assert_eq!(round_trip, config);

        let state = Arc::new(
            NetworkProxyState::from_remote_launch_config(
                RemoteNetworkProxyLaunchConfig::new(remote),
                executor_os,
            )
            .unwrap(),
        );
        // 策略编辑与载体构造必须保持上线配置的内容不漂移。
        state.add_allowed_domain("added.example.com").await.unwrap();
        let proxy = NetworkProxy::builder()
            .state(state)
            .managed_by_nova(/*managed_by_nova*/ false)
            .build()
            .await
            .unwrap();
        config.upsert_domain_permission(
            "added.example.com".into(),
            crate::NetworkDomainPermission::Allow,
            crate::normalize_host,
        );
        assert_eq!(
            proxy
                .remote_launch_config(DefaultFalse)
                .await
                .unwrap()
                .proxy
                .into_network_proxy_config(),
            config
        );
    }
}

#[test]
fn transparent_tcp_round_trips_and_requires_managed_socks() {
    let config = NetworkProxyConfig {
        enabled: true,
        enable_socks5: true,
        transparent_tcp: true,
        dangerously_allow_all_unix_sockets: Some(false),
        allow_local_binding: Some(false),
        ..NetworkProxyConfig::default()
    };
    let remote = RemoteNetworkProxyConfig::from_effective_config(&config)
        .expect("supported transparent TCP config");
    assert!(remote.transparent_tcp);
    assert_eq!(remote.into_network_proxy_config(), config);
    crate::build_config_state(config, Default::default(), crate::Platform::Linux)
        .expect("enabled managed SOCKS supports transparent TCP");

    let invalid = NetworkProxyConfig {
        transparent_tcp: true,
        ..NetworkProxyConfig::default()
    };
    assert!(
        crate::build_config_state(invalid, Default::default(), crate::Platform::Linux).is_err()
    );
}

#[test]
fn rejects_unsupported_configuration() {
    let cases = [
        (
            "MITM",
            NetworkProxyConfig {
                enabled: true,
                mitm: true,
                ..NetworkProxyConfig::default()
            },
        ),
        (
            "credential broker",
            NetworkProxyConfig {
                enabled: true,
                credential_broker: true,
                ..NetworkProxyConfig::default()
            },
        ),
        (
            "plaintext credential injection",
            NetworkProxyConfig {
                enabled: true,
                dangerously_allow_plaintext_credential_injection: true,
                ..NetworkProxyConfig::default()
            },
        ),
        (
            "MITM hooks",
            NetworkProxyConfig {
                enabled: true,
                mitm_hooks: vec!["hook".to_string()],
                ..NetworkProxyConfig::default()
            },
        ),
    ];

    for (feature, config) in cases {
        assert!(
            RemoteNetworkProxyConfig::from_effective_config(&config).is_err(),
            "{feature} must not cross the remote executor boundary"
        );
    }
}

#[test]
fn accepts_unsupported_configuration_when_proxy_is_disabled() {
    let config = NetworkProxyConfig {
        mitm: true,
        credential_broker: true,
        dangerously_allow_plaintext_credential_injection: true,
        mitm_hooks: vec!["hook".to_string()],
        ..NetworkProxyConfig::default()
    };

    let remote = RemoteNetworkProxyConfig::from_effective_config(&config)
        .expect("disabled proxy configuration does not cross the executor boundary");

    assert!(!remote.enabled);
}

#[test]
fn launch_config_materializes_audit_and_execution_attribution() {
    let proxy = RemoteNetworkProxyConfig::from_effective_config(&NetworkProxyConfig {
        enabled: true,
        ..NetworkProxyConfig::default()
    })
    .expect("supported remote config");
    let audit_metadata = NetworkProxyAuditMetadata {
        conversation_id: Some("conversation-1".to_string()),
        turn_id: Some("turn-1".to_string()),
    };
    let state = NetworkProxyState::from_remote_launch_config(
        RemoteNetworkProxyLaunchConfig {
            proxy,
            audit_metadata: audit_metadata.clone(),
            environment_id: Some("remote".to_string()),
            execution_id: Some("execution-1".to_string()),
            policy_decision_timeout_ms: None,
        },
        crate::Platform::native(),
    )
    .expect("remote launch state");

    assert_eq!(state.audit_metadata(), &audit_metadata);
    assert_eq!(state.environment_id(), Some("remote"));
    assert_eq!(state.execution_id().as_deref(), Some("execution-1"));
}

#[test]
fn policy_decision_callback_timeout_round_trips() {
    let config = RemoteNetworkProxyConfig::from_effective_config(&NetworkProxyConfig::default())
        .expect("supported remote config");
    let mut launch = RemoteNetworkProxyLaunchConfig::new(config);
    let without_timeout = serde_json::to_value(&launch).expect("serialize launch config");
    assert_eq!(without_timeout.get("policyDecisionTimeoutMs"), None);
    launch.policy_decision_timeout_ms = Some(900_000);
    let with_timeout = serde_json::to_value(&launch).expect("serialize launch timeout");
    assert_eq!(with_timeout["policyDecisionTimeoutMs"], 900_000);
    assert_eq!(
        serde_json::from_value::<RemoteNetworkProxyLaunchConfig>(with_timeout)
            .expect("deserialize launch timeout"),
        launch
    );
}

// 对位 codex 39f4277087 remote_config_tests.rs：省略/显式值在各 executor 的
// LocalBindingPolicy 下的归一矩阵；RequireTrue 下显式 false 被 MXC ensure 拒绝。
#[tokio::test]
async fn local_binding_is_resolved_for_each_executor() -> anyhow::Result<()> {
    use crate::LocalBindingPolicy::DefaultFalse;
    use crate::LocalBindingPolicy::RequireTrue;
    for (binding, policy, expected) in [
        (None, DefaultFalse, Some(false)),
        (None, RequireTrue, Some(true)),
        (Some(false), DefaultFalse, Some(false)),
        (Some(false), RequireTrue, None),
        (Some(true), DefaultFalse, Some(true)),
    ] {
        let config = NetworkProxyConfig {
            enabled: true,
            allow_local_binding: binding,
            ..Default::default()
        };
        let mut state = crate::runtime::network_proxy_state_for_policy(config);
        state.local_binding_policy = RequireTrue;
        let proxy = crate::NetworkProxy::builder()
            .state(std::sync::Arc::new(state))
            .managed_by_nova(false)
            .build()
            .await?;
        assert_eq!(
            proxy
                .remote_launch_config(policy)
                .await
                .ok()
                .map(|launch| launch.proxy.allow_local_binding),
            expected,
        );
    }
    Ok(())
}
