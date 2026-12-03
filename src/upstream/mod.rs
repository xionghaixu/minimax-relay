// upstream/mod.rs - 上游网关通信与风控层
//
// 所有发往 MiniMax 上游的请求头、风控闸门、熔断守卫、错误映射与账单接口均收敛在本层：
// - gate.rs    : 并发槽 + 最小请求间隔 + jitter（Account / SlotPermit）
// - guard.rs   : 桌面端漂移阻断 + 运行时风控熔断守卫（RiskGuard）
// - errors.rs  : 上游业务错误码与 HTTP 状态映射（对齐 MiniMax Code v3.1.22）
// - client.rs  : 托管模型网关请求构造与 401 单次同步重试
// - billing.rs : OP 积分 / 5 小时与周额度 / 每日签到接口
pub mod billing;
pub mod client;
pub mod errors;
pub mod gate;
pub mod guard;

pub use gate::{Account, SlotPermit};
pub use guard::RiskGuard;
