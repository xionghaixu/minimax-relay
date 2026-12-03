// desktop/mod.rs - MiniMax Code 桌面端只读适配层
//
// 所有与 MiniMax Code 桌面端目录/文件强耦合的逻辑都收敛在本层：
// - auth.rs  : 只读同步 ~/.minimax/auth/prod/cn/mcode-public/auth.json
// - asar.rs  : 零依赖只读 Electron app.asar 索引读取器
// - probe.rs : 桌面端版本与协议/风控漂移检测器
pub mod asar;
pub mod auth;
pub mod probe;

pub use auth::AuthHandle;
pub use probe::{probe_desktop, ProbeStamp};
