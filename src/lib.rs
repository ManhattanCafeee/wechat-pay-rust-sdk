#![doc = include_str!("../README.md")]
// 本 crate 不含任何 unsafe 代码：所有类型依赖自动派生的 Send/Sync，
// 原先的 22 处 `unsafe impl Send/Sync` 已删除。
// 编译期由 tests/offline.rs::public_types_are_send_and_sync 守住这个性质。
#![forbid(unsafe_code)]
/// HTTP 实现层：`maybe-async` 在编译期把同一份源码改写为同步或异步 API。
pub mod async_impl;
pub mod cert;
pub mod error;
pub(crate) mod macros;
/// 请求参数与回调通知模型（`Serialize`）。
pub mod model;
pub mod notify;
pub mod pay;
/// 支付方式枚举。注意：crate 内部并未使用它。
pub mod pay_type;
/// HTTP 方法枚举。
pub mod request;
/// 响应模型（`Deserialize`）。
pub mod response;
pub mod retry;
/// RSA-SHA256（PKCS#1 v1.5）签名。
pub mod sign;
/// Base64、随机单号、X.509 解析与 RSA 验签等公开助手。
pub mod util;
