use base64::engine::general_purpose;
use base64::{DecodeError, Engine};
use rsa::pkcs8::DecodePublicKey;
use rsa::sha2::{Digest, Sha256};
use rsa::{Pkcs1v15Sign, RsaPublicKey};
use std::error::Error;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::error::PayError;

/// 用 PEM 公钥验证 RSA-SHA256（PKCS#1 v1.5）签名，`signature_b64` 为 base64。
///
/// 微信支付 v3 的应答验签与回调验签都走这条路径；平台证书轮换时由调用方
/// 先从证书列表里挑出对应公钥再传进来。
///
/// ⚠ 每次调用都会**重新解析** `pub_key_pem`。要「解析一次、验签多次」（平台证书索引的
/// 热路径），crate 内部用 `parse_rsa_public_key` + `verify_rsa_sha256_with_key`。
pub fn verify_rsa_sha256(
    pub_key_pem: &str,
    message: &str,
    signature_b64: &str,
) -> Result<(), PayError> {
    let pub_key = parse_rsa_public_key(pub_key_pem)?;
    verify_rsa_sha256_with_key(&pub_key, message, signature_b64)
}

/// 解析 PEM 公钥（SubjectPublicKeyInfo）。
///
/// 单拆出来是为了让调用方能缓存解析结果：`PlatformKeys` 的索引对每个 serial
/// 只解析一次。失败映射与 [`verify_rsa_sha256`] 一致（`VerifyError`）。
pub(crate) fn parse_rsa_public_key(pem: &str) -> Result<RsaPublicKey, PayError> {
    #[cfg(test)]
    RSA_PEM_PARSE_COUNT.with(|count| count.set(count.get() + 1));
    RsaPublicKey::from_public_key_pem(pem)
        .map_err(|e| PayError::VerifyError(format!("public key parser error: {e}")))
}

/// 用**已解析**的公钥验证 RSA-SHA256（PKCS#1 v1.5）签名，`signature_b64` 为 base64。
pub(crate) fn verify_rsa_sha256_with_key(
    pub_key: &RsaPublicKey,
    message: &str,
    signature_b64: &str,
) -> Result<(), PayError> {
    let hashed = Sha256::new().chain_update(message).finalize();
    let signature = base64_decode(signature_b64)?;
    pub_key
        .verify(Pkcs1v15Sign::new::<Sha256>(), &hashed, signature.as_slice())
        .map_err(|e| PayError::VerifyError(e.to_string()))
}

// 公钥 PEM 的解析次数（仅测试用）。
//
// `PlatformKeys`「同一把钥匙只解析一次」这条性质靠它证明；用线程局部量而不是全局
// 原子量，免得与并行的其它单测互相污染计数。
// （这里是普通注释而非文档注释：`///` 挂在 `thread_local!` 宏调用上会被判为
// unused doc comment，而 CI 的 `-D warnings` 会把它变成硬错误。）
#[cfg(test)]
thread_local! {
    static RSA_PEM_PARSE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// 当前线程累计解析公钥 PEM 的次数（仅测试用）。
#[cfg(test)]
pub(crate) fn rsa_pem_parse_count() -> usize {
    RSA_PEM_PARSE_COUNT.with(std::cell::Cell::get)
}

/// 生成一个随机的商户订单号：UUID v4 去掉连字符后的 32 位十六进制串。
pub fn random_trade_no() -> String {
    Uuid::new_v4().simple().to_string()
}

/// 当前 Unix 时间戳（秒）。
///
/// 签名串里的 `timestamp` 字段与回调通知的防重放校验都用它取「现在」。
/// 直接读系统时钟；若系统时钟早于 1970-01-01（`duration_since` 返回 `Err`），
/// 返回 0 而不是 panic。
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Base64 编码（STANDARD 字母表，带 padding）。
///
/// 微信的签名、密文、证书都走这一套，不要换成 URL-safe 字母表。
pub fn base64_encode<S>(content: S) -> String
where
    S: AsRef<[u8]>,
{
    general_purpose::STANDARD.encode(content)
}

/// Base64 解码（STANDARD 字母表）。
pub fn base64_decode<S>(content: S) -> Result<Vec<u8>, DecodeError>
where
    S: AsRef<[u8]>,
{
    general_purpose::STANDARD.decode(content.as_ref())
}

/// 把平台的 **PEM 证书**转换为 PEM 格式的**公钥**。
///
/// 用于 `GET /v3/certificates`：`encrypt_certificate.ciphertext` 解密出来的证书是
/// **PEM**（不是 DER），这里取出其中的 SubjectPublicKeyInfo，再重新包成
/// `-----BEGIN PUBLIC KEY-----`，供 [`verify_rsa_sha256`] 验签。
/// 换行由 [`pem::encode_config`] 按 LF、每行 64 列输出。
pub fn x509_to_pem(content: &[u8]) -> Result<String, Box<dyn Error>> {
    let cert_pem = pem::parse(content)?;
    let (_, cert) = x509_parser::parse_x509_certificate(cert_pem.contents())?;
    let pub_key = pem::Pem::new("PUBLIC KEY", cert.public_key().raw);
    let config = pem::EncodeConfig::new().set_line_ending(pem::LineEnding::LF);
    Ok(pem::encode_config(&pub_key, config))
}

/// 返回 `(证书当前是否有效, not_after 的 unix 秒时间戳)`。
///
/// 用于平台证书的到期过滤：`GET /v3/certificates` 的响应里可能带着已过期的证书
/// （轮换期新旧两张都在有效期内时两张都会保留，过期的则应当丢弃）。
///
/// 解析失败返回 [`PayError::VerifyError`]：与库其余错误类型一致，调用方可以直接 `?`。
pub fn x509_is_valid(content: &[u8]) -> Result<(bool, i64), PayError> {
    fn invalid(error: impl std::fmt::Display) -> PayError {
        PayError::VerifyError(format!("平台证书解析失败: {error}"))
    }
    let pem = pem::parse(content).map_err(invalid)?;
    let (_, cert) = x509_parser::parse_x509_certificate(pem.contents()).map_err(invalid)?;
    // 读取到证书的有效期
    let expire_time = cert.validity().is_valid();
    Ok((expire_time, cert.validity.not_after.timestamp()))
}

/// 账单日期是否合法：官方要求 `yyyy-MM-dd`。
///
/// SDK 不引入时间库（见 [`now_unix_secs`] 的取舍），这里只做**形状**校验：
/// 具体日期（以及「只能取 T-1、三个月内」这条业务规则）由调用方负责。
pub(crate) fn is_bill_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

/// 微信支付官方允许的账单下载域名白名单（官方默认网关模式）。
const OFFICIAL_WECHAT_PAY_HOSTS: [&str; 2] = ["api.mch.weixin.qq.com", "api2.mch.weixin.qq.com"];

/// 将 URL 脱敏后再拼入报错消息：
/// * 剥离 `#fragment` 与 `?query`（避免泄漏 `token=`）；
/// * 剥离 authority 中的 `userinfo@`（避免 `user:secret@host` 认证凭据进入日志）；
/// * 转义控制字符、空白字符与反斜杠（防止 CRLF 日志注入或原始控制字节透传）。
fn redact_url_for_error(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    let (base, had_query) = match without_fragment.split_once('?') {
        Some((prefix, _)) => (prefix, true),
        None => (without_fragment, false),
    };
    let redacted_userinfo = if let Some((scheme, rest)) = base.split_once("://") {
        let (authority, tail) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if let Some((_, host_port)) = authority.rsplit_once('@') {
            format!("{scheme}://<redacted>@{host_port}{tail}")
        } else {
            base.to_string()
        }
    } else {
        base.to_string()
    };
    let mut sanitized = String::with_capacity(redacted_userinfo.len());
    for ch in redacted_userinfo.chars() {
        if ch.is_control() || ch.is_whitespace() || ch == '\\' {
            sanitized.extend(ch.escape_default());
        } else {
            sanitized.push(ch);
        }
    }
    if had_query {
        sanitized.push_str("?<redacted>");
    }
    sanitized
}

/// 拆出 URL 的规范 `(scheme, host, port)`，用于网关同源校验。
fn url_origin(parsed: &reqwest::Url) -> Option<(String, String, u16)> {
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((scheme, host, port))
}

/// 校验并解析账单下载地址，返回**可直接发请求的 [`reqwest::Url`]** 与**参与签名的 `path?query`**。
///
/// `download_url` 来自「申请交易账单」的应答，但会被原样带商户签名请求，因此强制执行以下约束：
/// * **禁止控制字符、空白、反斜杠、`@` userinfo 与 `#` fragment** —— 阻断
///   `https://api.mch.weixin.qq.com@evil.example/v3/...` 这类 URL 解析绕过；
/// * **必须在 `/v3/` 之下且不含 `.` / `..` 路径段** —— 防止路径穿越或变成「给任意 URL 签名」；
/// * **Origin（scheme + host + port）白名单**：
///   * 官方默认网关模式（已配置网关全为官方微信 HTTPS 域名）：只允许 `https` 且 host 属于
///     `api.mch.weixin.qq.com` / `api2.mch.weixin.qq.com`（端口 443）；
///   * 自定义网关 / 联调模式（例如 `with_base_url("http://127.0.0.1:...")`）：只允许与已配置的
///     主域名或备域名**完全同源**（scheme、host、port 全部一致）。
///
/// 返回解析后的 `reqwest::Url`，调用方直接传给 `client.get(parsed_url)`，确保校验目标与
/// 实际发出的请求之间不存在解析器差异。错误消息不回显查询串，避免泄漏 `token=`。
pub(crate) fn parse_and_validate_bill_download_url(
    url: &str,
    configured_gateways: &[&str],
) -> Result<(reqwest::Url, String), PayError> {
    let safe_url = redact_url_for_error(url);
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\')
    {
        return Err(PayError::VerifyError(format!(
            "账单下载地址包含非法字符: {safe_url}"
        )));
    }
    let parsed = reqwest::Url::parse(url)
        .map_err(|_| PayError::VerifyError(format!("账单下载地址不是合法绝对 URL: {safe_url}")))?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(PayError::VerifyError(format!(
            "账单下载地址不允许包含用户信息: {safe_url}"
        )));
    }
    if parsed.fragment().is_some() {
        return Err(PayError::VerifyError(format!(
            "账单下载地址不允许包含 fragment: {safe_url}"
        )));
    }

    let Some(target_origin) = url_origin(&parsed) else {
        return Err(PayError::VerifyError(format!(
            "账单下载地址缺少合法协议或主机名: {safe_url}"
        )));
    };
    if !matches!(target_origin.0.as_str(), "https" | "http") {
        return Err(PayError::VerifyError(format!(
            "账单下载地址仅支持 http(s): {safe_url}"
        )));
    }

    // 在规范化前的原始路径里检查 `.` / `..` 段，防止 `/v3/../admin` 等穿越尝试。
    let raw_after_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    let Some((_, raw_path_and_query)) = raw_after_scheme.split_once('/') else {
        return Err(PayError::VerifyError(format!(
            "账单下载地址缺少路径: {safe_url}"
        )));
    };
    let raw_path = raw_path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    if raw_path.split('/').any(|seg| seg == "." || seg == "..") {
        return Err(PayError::VerifyError(format!(
            "账单下载地址不允许包含相对路径段: {safe_url}"
        )));
    }
    if !parsed.path().starts_with("/v3/") {
        return Err(PayError::VerifyError(format!(
            "账单下载地址必须在 /v3/ 之下: {safe_url}"
        )));
    }

    let gateway_origins: Vec<(String, String, u16)> = configured_gateways
        .iter()
        .filter_map(|gw| reqwest::Url::parse(gw).ok())
        .filter_map(|u| url_origin(&u))
        .collect();
    let is_official_mode = !gateway_origins.is_empty()
        && gateway_origins.iter().all(|(scheme, host, port)| {
            scheme == "https" && OFFICIAL_WECHAT_PAY_HOSTS.contains(&host.as_str()) && *port == 443
        });

    let origin_allowed = if is_official_mode {
        target_origin.0 == "https"
            && OFFICIAL_WECHAT_PAY_HOSTS.contains(&target_origin.1.as_str())
            && target_origin.2 == 443
    } else {
        gateway_origins.contains(&target_origin)
    };
    if !origin_allowed {
        return Err(PayError::VerifyError(format!(
            "账单下载地址主机或协议不在允许白名单内: {safe_url}"
        )));
    }

    let path_and_query = match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_string(),
    };
    Ok((parsed, path_and_query))
}

#[cfg(test)]
mod tests {
    use super::random_trade_no;

    #[test]
    fn random_trade_no_is_32_ascii_hex_chars() {
        let trade_no = random_trade_no();
        assert_eq!(trade_no.len(), 32);
        assert!(
            trade_no.chars().all(|c| c.is_ascii_hexdigit()),
            "订单号应为 ASCII 十六进制串，实际为 {trade_no}"
        );
    }

    #[test]
    fn random_trade_no_differs_across_calls() {
        assert_ne!(random_trade_no(), random_trade_no(), "两次调用应不同");
    }

    #[test]
    fn bill_date_shape_is_validated() {
        assert!(super::is_bill_date("2026-09-28"));
        for bad in ["2026-9-28", "20260928", "2026-09-2x", "", "2026/09/28"] {
            assert!(!super::is_bill_date(bad), "{bad} 不该通过");
        }
    }

    #[test]
    fn bill_download_url_enforces_v3_https_and_host_allowlist() {
        let official = ["https://api.mch.weixin.qq.com"];
        // 官方模式：主备两个官方域名均允许
        for url in [
            "https://api.mch.weixin.qq.com/v3/billdownload/file?token=abc",
            "https://api2.mch.weixin.qq.com/v3/billdownload/file?token=abc",
        ] {
            let (_, pq) = super::parse_and_validate_bill_download_url(url, &official)
                .expect("官方地址应当被接受");
            assert_eq!(pq, "/v3/billdownload/file?token=abc");
        }

        // 官方模式：拒绝第三方域名、明文 HTTP、userinfo @ 欺骗、控制字符、非默认端口、路径穿越、fragment
        for bad in [
            "https://evil.example.com/v3/billdownload/file?token=secret123",
            "https://user:secret_pass@evil.example.com/v3/billdownload/file?token=secret123",
            "https://api.mch.weixin.qq.com@evil.example.com/v3/billdownload/file?token=secret123",
            "https://api.mch.weixin.qq.com/v3/billdownload/file\r\nInjected: 1?token=secret123",
            "https://api.mch.weixin.qq.com/v3\\billdownload/file?token=secret123",
            "https://api.mch.weixin.qq.com:8443/v3/billdownload/file?token=secret123",
            "http://api.mch.weixin.qq.com/v3/billdownload/file?token=secret123",
            "https://api.mch.weixin.qq.com/v3/../admin?token=secret123",
            "https://api.mch.weixin.qq.com/v3/billdownload/file?token=secret123#frag",
            "https://api.mch.weixin.qq.com/",
            "https://api.mch.weixin.qq.com",
            "not-a-url",
        ] {
            let err = super::parse_and_validate_bill_download_url(bad, &official)
                .expect_err(&format!("{bad} 不该被接受"));
            let rendered = err.to_string();
            assert!(
                !rendered.contains("secret123"),
                "错误消息不得泄漏 token 查询参数: {rendered}"
            );
            assert!(
                !rendered.contains("secret_pass"),
                "错误消息不得泄漏 userinfo 凭据: {rendered}"
            );
            assert!(
                !rendered.chars().any(|c| c.is_control()),
                "错误消息不得包含原始控制字符: {rendered:?}"
            );
        }

        // 自定义联调网关模式：只允许与配置网关完全同源（scheme + host + port）
        let local = ["http://127.0.0.1:9817"];
        let (_, pq) = super::parse_and_validate_bill_download_url(
            "http://127.0.0.1:9817/v3/billdownload/file?token=abc",
            &local,
        )
        .expect("同源联调网关应当可用");
        assert_eq!(pq, "/v3/billdownload/file?token=abc");

        for bad_local in [
            "http://127.0.0.1:9999/v3/billdownload/file?token=abc",
            "http://169.254.169.254/v3/billdownload/file?token=abc",
            "https://127.0.0.1:9817/v3/billdownload/file?token=abc",
            "https://api.mch.weixin.qq.com/v3/billdownload/file?token=abc",
        ] {
            assert!(
                super::parse_and_validate_bill_download_url(bad_local, &local).is_err(),
                "{bad_local} 不应跨越联调网关白名单"
            );
        }
    }
}
