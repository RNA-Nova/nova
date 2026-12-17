use std::sync::Arc;

use http::HeaderMap;
use nova_exec_server::AuthError;
use nova_exec_server::AuthProvider;
use nova_exec_server::AuthProviderFuture;
use nova_exec_server::SharedAuthProvider;
use nova_exec_server_aws_auth::AwsAuthConfig;
use nova_exec_server_aws_auth::AwsAuthContext;
use nova_exec_server_aws_auth::AwsAuthError;
use nova_exec_server_aws_auth::AwsRequestToSign;
use nova_exec_server_http_client::HttpClientFactory;
use nova_exec_server_http_client::Request;
use nova_exec_server_http_client::RequestBody;
use nova_exec_server_http_client::RequestCompression;

pub async fn aws_sigv4_auth_provider(
    mut config: AwsAuthConfig,
    http_client_factory: HttpClientFactory,
) -> Result<SharedAuthProvider, AwsAuthError> {
    config.profile = config
        .profile
        .map(|profile| profile.trim().to_string())
        .filter(|profile| !profile.is_empty());
    config.region = config
        .region
        .map(|region| region.trim().to_string())
        .filter(|region| !region.is_empty());
    let context = if config.profile.is_some() {
        AwsAuthContext::load_profile(config, http_client_factory).await
    } else {
        AwsAuthContext::load(config, http_client_factory).await
    }?;
    Ok(Arc::new(AwsSigV4AuthProvider { context }))
}

#[derive(Debug)]
struct AwsSigV4AuthProvider {
    context: AwsAuthContext,
}

impl AuthProvider for AwsSigV4AuthProvider {
    fn add_auth_headers(&self, _headers: &mut HeaderMap) {}

    fn apply_auth(&self, mut request: Request) -> AuthProviderFuture<'_> {
        Box::pin(async move {
            let prepared = request.prepare_body_for_send().map_err(AuthError::Build)?;
            let signed = self
                .context
                .sign(AwsRequestToSign {
                    method: request.method.clone(),
                    url: request.url.clone(),
                    headers: prepared.headers.clone(),
                    body: prepared.body_bytes(),
                })
                .await
                .map_err(|error| {
                    if error.is_retryable() {
                        AuthError::Transient(error.to_string())
                    } else {
                        AuthError::Build(error.to_string())
                    }
                })?;
            request.url = signed.url;
            request.headers = signed.headers;
            request.body = prepared.body.map(RequestBody::Raw);
            request.compression = RequestCompression::None;
            Ok(request)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use http::Method;
    use nova_exec_server_aws_auth::AwsAccessKeys;
    use std::time::Duration;

    // 对位上游 exec_server_auth_tests.rs::test_provider：固定凭据的签名上下文。
    async fn test_provider() -> AwsSigV4AuthProvider {
        let context = AwsAuthContext::load_with_access_keys(
            AwsAuthConfig {
                profile: None,
                region: Some("us-east-1".to_string()),
                service: "execute-api".to_string(),
            },
            AwsAccessKeys {
                access_key_id: "test-access-key".to_string(),
                secret_access_key: "test-secret-key".to_string(),
                session_token: Some("test-session-token".to_string()),
            },
            HttpClientFactory::new(
                nova_exec_server_http_client::OutboundProxyPolicy::ReqwestDefault,
            ),
        )
        .await
        .expect("load fixture signing context");
        AwsSigV4AuthProvider { context }
    }

    // 对位上游 signs_requests_without_changing_payload_or_metadata：
    // GET/POST/zstd 压缩三种形态下，签名不改变方法/URL/timeout/body 与既有头。
    #[tokio::test]
    async fn signs_requests_without_changing_payload_or_metadata() {
        let provider = test_provider().await;
        let url = "https://executor.example.com/connect?environment_id=environment-1";
        for mut request in [
            Request::new(Method::GET, url.to_string()),
            Request::new(Method::POST, url.to_string())
                .with_json(&serde_json::json!({"transport": "direct_jsonrpc_v1"})),
            Request::new(Method::POST, url.to_string())
                .with_json(&serde_json::json!({"transport": "direct_jsonrpc_v1"}))
                .with_compression(RequestCompression::Zstd),
        ] {
            request
                .headers
                .insert("session_id", HeaderValue::from_static("session-1"));
            request
                .headers
                .insert("x-custom-header", HeaderValue::from_static("preserved"));
            request.timeout = Some(Duration::from_secs(3));
            let method = request.method.clone();
            let expected = request
                .prepare_body_for_send()
                .expect("prepare fixture body");
            let signed = provider
                .apply_auth(request)
                .await
                .expect("sign fixture request");

            assert_eq!(signed.method, method);
            assert_eq!(signed.url, url);
            assert_eq!(signed.timeout, Some(Duration::from_secs(3)));
            assert_eq!(signed.body, expected.body.clone().map(RequestBody::Raw));
            assert_eq!(signed.compression, RequestCompression::None);
            for (name, value) in &expected.headers {
                assert_eq!(signed.headers.get(name), Some(value));
            }
            assert_eq!(signed.headers["x-amz-security-token"], "test-session-token");
            assert!(signed.headers.contains_key("x-amz-date"));
            let authorization = signed.headers[http::header::AUTHORIZATION]
                .to_str()
                .unwrap();
            assert!(authorization.starts_with("AWS4-HMAC-SHA256 "));
            assert!(authorization.contains("/us-east-1/execute-api/aws4_request"));
            assert_eq!(signed.prepare_body_for_send().unwrap().body, expected.body);
        }
    }

    // 对位上游 invalid_signing_request_is_a_permanent_auth_error：
    // 非法 URL 属永久 AuthError::Build（不可重试）。
    #[tokio::test]
    async fn invalid_signing_request_is_a_permanent_auth_error() {
        let provider = test_provider().await;
        let error = provider
            .apply_auth(Request::new(Method::GET, "not a URL".to_string()))
            .await
            .expect_err("invalid URL should fail signing");
        assert!(matches!(error, AuthError::Build(_)));
    }
}
