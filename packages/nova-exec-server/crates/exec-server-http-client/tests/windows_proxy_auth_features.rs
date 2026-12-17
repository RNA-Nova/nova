//! Windows 代理鉴权的 curl 特性守卫（对位 codex 0.172 同名文件）：
//! NTLM/SPNEGO/SSPI 是 Windows 代理鉴权实现的底层依赖，静态 curl 缺任一特性
//! 都会让 Windows proxy-auth 在真实代理前失效。
#![cfg(windows)]

#[test]
fn curl_supports_windows_proxy_authentication() {
    let version = curl::Version::get();
    assert!(
        version.feature_ntlm() && version.feature_spnego() && version.feature_sspi(),
        "{version:?}"
    );
}
