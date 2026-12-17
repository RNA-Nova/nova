//! 移植自 codex network-proxy `upstream_tests.rs`。
//! 裁点：`mitm_upstream_client_trusts_startup_custom_ca` 依赖 certs.rs 的自定义 CA
//! 根存储（MITM 面），第一期未移植，随之裁掉。

use super::*;
use crate::NetworkProxyConfig;
use crate::state::network_proxy_state_for_policy;
use pretty_assertions::assert_eq;
use rama_net::address::Host;
use rama_net::address::HostWithPort;
use std::sync::Arc;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

// 对位 codex 39f4277087：私网地址经上行代理是显式 opt-in（VPN 场景），
// loopback/链路本地/组播等特用地址任何情况下都直连。
#[test]
fn private_ip_upstream_routing_is_opt_in() {
    let proxy = ProxyAddress::try_from("http://127.0.0.1:43128").unwrap();

    for enabled in [false, true] {
        let config = ProxyConfig {
            http: Some(proxy.clone()),
            https: Some(proxy.clone()),
            proxy_private_ips_via_upstream: enabled,
            ..ProxyConfig::default()
        };
        for (host, use_proxy) in [
            ("10.0.0.1", enabled),
            ("172.16.0.1", enabled),
            ("192.168.0.1", enabled),
            ("100.68.58.50", enabled),
            ("fd00::1", enabled),
            ("::ffff:100.68.58.50", enabled),
            ("localhost", false),
            ("127.0.0.1", false),
            ("::1", false),
            ("169.254.169.254", false),
            ("fe80::1", false),
            ("0.0.0.0", false),
            ("224.0.0.1", false),
            ("192.0.2.1", false),
            ("240.0.0.1", false),
            ("example.com", true),
            ("100.63.255.255", true),
            ("100.128.0.0", true),
        ] {
            let target = HostWithPort::new(host.parse::<Host>().unwrap(), /*port*/ 443);
            for is_secure in [false, true] {
                assert_eq!(
                    config.proxy_for_target(&target, is_secure),
                    use_proxy.then(|| proxy.clone()),
                    "host={host}, enabled={enabled}, secure={is_secure}"
                );
            }
        }
    }
}

async fn capture_proxy_request(
    uri: String,
    listener: TcpListener,
    proxy_config: ProxyConfig,
) -> String {
    let network = NetworkProxyConfig {
        allow_local_binding: Some(true),
        ..NetworkProxyConfig::default()
    };
    let state = Arc::new(network_proxy_state_for_policy(network));
    let client = UpstreamClient::new(
        proxy_config,
        TargetCheckedTcpConnector::new(state),
        client_root_certs(),
    );
    let request = Request::builder()
        .uri(uri)
        .header(TOOL_CALL_HEADER, "from-command")
        .body(Body::empty())
        .unwrap();

    let capture = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(socket.read_u8().await.unwrap());
            assert!(bytes.len() < 8192);
        }
        socket
            .write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        String::from_utf8(bytes).unwrap()
    };
    let (wire, _) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(capture, client.serve(request))
    })
    .await
    .expect("request reached proxy or direct destination");
    wire
}

#[tokio::test]
async fn tool_call_header_is_scoped_to_the_configured_upstream_and_execution() {
    async fn exchange(scheme: &str, call_id: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let proxy = ProxyAddress::try_from(addr.to_string()).unwrap();
        let endpoint = ProxyAddress::try_from(format!("http://{addr}")).unwrap();
        let config = ProxyConfig {
            http: Some(proxy.clone()),
            https: Some(proxy),
            attribution: Some(ToolCallAttribution {
                endpoint,
                call_id: HeaderValue::from_static(call_id),
            }),
            ..ProxyConfig::default()
        };
        capture_proxy_request(format!("{scheme}://same.example/path"), listener, config).await
    }

    let (http, https) = tokio::join!(exchange("http", "call-A"), exchange("https", "exec-B"));
    assert!(http.starts_with("GET "));
    assert!(https.starts_with("CONNECT same.example:443 "));
    for (wire, expected) in [(http, "call-A"), (https, "exec-B")] {
        let ids: Vec<_> = wire
            .lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(name, _)| name.eq_ignore_ascii_case(TOOL_CALL_HEADER.as_str()))
            .map(|(_, value)| value)
            .collect();
        assert_eq!(ids, vec![expected]);
    }
}

#[tokio::test]
async fn direct_and_other_proxy_requests_strip_tool_call_headers() {
    let trusted = ProxyAddress::try_from("http://other-proxy.test:8889").unwrap();
    for (scheme, use_proxy, enabled) in [
        ("http", false, true),
        ("http", true, false),
        ("http", true, true),
        ("https", true, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let proxy = ProxyAddress::try_from(format!("http://{address}")).unwrap();
        let uri = if use_proxy {
            format!("{scheme}://same.example/path")
        } else {
            format!("http://{address}/path")
        };
        let config = ProxyConfig {
            http: use_proxy.then(|| proxy.clone()),
            https: use_proxy.then_some(proxy),
            attribution: enabled.then(|| ToolCallAttribution {
                endpoint: trusted.clone(),
                call_id: HeaderValue::from_static("call-A"),
            }),
            ..ProxyConfig::default()
        };
        let wire = capture_proxy_request(uri, listener, config).await;
        assert!(
            !wire
                .to_ascii_lowercase()
                .contains(TOOL_CALL_HEADER.as_str())
        );
    }
}

#[tokio::test]
async fn split_upstreams_attribute_only_the_selected_hop_regardless_of_origin_port() {
    for (uri, secure) in [
        ("http://same.example:443/path", false),
        ("https://same.example:80/path", true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let active =
            ProxyAddress::try_from(format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let other = ProxyAddress::try_from("http://unused-proxy.test:8889").unwrap();
        let (http, https) = if secure {
            (other, active)
        } else {
            (active, other)
        };
        let config = ProxyConfig {
            http: Some(http),
            https: Some(https.clone()),
            attribution: Some(ToolCallAttribution {
                endpoint: https,
                call_id: HeaderValue::from_static("exec-A"),
            }),
            ..ProxyConfig::default()
        };
        let wire = capture_proxy_request(uri.to_string(), listener, config).await;
        assert_eq!(
            wire.to_ascii_lowercase()
                .contains(TOOL_CALL_HEADER.as_str()),
            secure
        );
        if secure {
            assert!(wire.starts_with("CONNECT same.example:80 "));
            assert!(wire.contains("exec-A"));
        }
    }
}
