// desktop/probe.rs - MiniMax Code 桌面端版本与风控/协议漂移探针（严格只读）
//
// 每次探测仅读取：
// 1. MiniMax Code 安装目录 resources/app.asar 内的 package.json（版本）与 model-resolver-helpers.js（UA + X-Mavis-* 头清单）
// 2. ~/.minimax/config.yaml 内的 provider.minimax.options.baseURL
// 3. ~/.minimax/auth/prod/cn/mcode-public/auth.json 的 schemaVersion 与 clientId
//
// 若检测到新增未适配的 X-Mavis/X-Minimax/X-MCode 请求头、UA 变更、网关 URL 变更或 auth schema 变更，
// 立刻标记 DriftLevel::RiskDrift，供 RiskGuard 自动暂停转发，避免升级调整风控后在不知情的情况下继续调用。
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use crate::config;
use crate::desktop::asar::AsarReader;
use crate::desktop::auth::inspect_auth_schema;
use crate::domain::risk::{DesktopProbeReport, DriftLevel};

const MODEL_RESOLVER_HELPERS_PATH: &str =
    "node_modules/@mavis/local-runtime-v2/dist/service/model-system/resolution/model-resolver-helpers.js";

/// 本项目已明确适配并发送的托管网关 X-Mavis-* 请求头集合（小写）
const KNOWN_MAVIS_HEADERS: &[&str] = &[
    "x-mavis-session-id",
    "x-mavis-agent-id",
    "x-mavis-timezone-offset",
    "x-mavis-turn-id",
    "x-mavis-turn-phase",
];

/// 文件变更指纹：用于定时巡检，仅当 app.asar 或 config.yaml 发生变化时才重新解析
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProbeStamp {
    pub asar_meta: Option<(u64, Option<SystemTime>)>,
    pub yaml_meta: Option<(u64, Option<SystemTime>)>,
    pub auth_meta: Option<(u64, Option<SystemTime>)>,
}

impl ProbeStamp {
    pub fn current() -> Self {
        let asar_path = detect_install_dir().map(|d| d.join("resources").join("app.asar"));
        let yaml_path = config::minimax_home().join("config.yaml");
        let auth_path = config::auth_json_path();
        Self {
            asar_meta: asar_path.as_deref().and_then(file_stamp),
            yaml_meta: file_stamp(&yaml_path),
            auth_meta: file_stamp(&auth_path),
        }
    }
}

fn file_stamp(p: &Path) -> Option<(u64, Option<SystemTime>)> {
    let m = std::fs::metadata(p).ok()?;
    Some((m.len(), m.modified().ok()))
}

/// 探测本机 MiniMax Code 安装目录（环境变量优先，其次常见安装路径）
pub fn detect_install_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("MINIMAX_INSTALL_DIR") {
        let p = PathBuf::from(env_dir.trim());
        if p.join("resources").join("app.asar").is_file() {
            return Some(p);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(&local).join("Programs").join("MiniMax Code"));
        candidates.push(PathBuf::from(&local).join("MiniMax Code"));
    }
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("MiniMax Code"));
    }
    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(pf86).join("MiniMax Code"));
    }
    candidates
        .into_iter()
        .find(|p| p.join("resources").join("app.asar").is_file())
}

/// 从 JS 文本中抽取所有引号内的 X-Mavis-* / X-Minimax-* / X-MCode-* 请求头（去重保序）
pub(crate) fn extract_custom_headers(js: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let bytes = js.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let q = bytes[i];
        if q == b'\'' || q == b'"' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == q {
                    break;
                }
                if bytes[j] == b'\n' || bytes[j] == b'\r' {
                    break;
                }
                j += 1;
            }
            if j < bytes.len() && bytes[j] == q {
                if let Ok(s) = std::str::from_utf8(&bytes[start..j]) {
                    let low = s.to_ascii_lowercase();
                    let is_target = low.starts_with("x-mavis-")
                        || low.starts_with("x-minimax-")
                        || low.starts_with("x-mcode-");
                    let valid_header = is_target
                        && low.len() <= 64
                        && low
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
                    if valid_header && !found.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                        found.push(s.to_string());
                    }
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// 从 model-resolver-helpers.js 抽取 MANAGED_PROVIDER_USER_AGENT 常量值
pub(crate) fn extract_managed_user_agent(js: &str) -> Option<String> {
    let idx = js.find("MANAGED_PROVIDER_USER_AGENT")?;
    let rest = &js[idx..];
    let eq = rest.find('=')?;
    let after = rest[eq + 1..].trim_start();
    let quote = after.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let body = &after[1..];
    let end = body.find(quote)?;
    Some(body[..end].to_string())
}

/// 纯函数评估探针规则（便于单测覆盖各类升级与风控漂移场景）
pub(crate) fn evaluate_contract(
    baseline_version: &str,
    installed_version: Option<String>,
    resolver_js: Option<&str>,
    yaml_base_url: Option<String>,
    auth_check: Option<Result<(Option<u64>, bool), String>>,
) -> DesktopProbeReport {
    let mut report = DesktopProbeReport {
        level: DriftLevel::Safe,
        installed_version: installed_version.clone(),
        baseline_version: baseline_version.to_string(),
        detected_base_url: yaml_base_url.clone(),
        checked_at: Some(Instant::now()),
        ..Default::default()
    };

    // 1. 检查 model-resolver-helpers.js（UA + 新增风控/审计头）
    if let Some(js) = resolver_js {
        let ua = extract_managed_user_agent(js);
        report.detected_user_agent = ua.clone();
        match ua.as_deref() {
            Some(u) if u == config::USER_AGENT => {}
            Some(other) => report.drift_items.push(format!(
                "桌面端托管 User-Agent 已变更：预期 {}，实测 {}",
                config::USER_AGENT,
                other
            )),
            None => report
                .drift_items
                .push("桌面端 model-resolver-helpers.js 未找到 MANAGED_PROVIDER_USER_AGENT".into()),
        }

        let headers = extract_custom_headers(js);
        for h in &headers {
            let low = h.to_ascii_lowercase();
            if !KNOWN_MAVIS_HEADERS.contains(&low.as_str()) {
                report.drift_items.push(format!(
                    "桌面端新增未适配的请求头：{h}（可能为新风控/审计字段）"
                ));
            }
        }
        report.detected_headers = headers;
    } else if installed_version.is_some() {
        report.drift_items.push(format!(
            "桌面端已安装但未找到 {MODEL_RESOLVER_HELPERS_PATH}（架构可能已大改）"
        ));
    } else {
        report
            .warnings
            .push("未在本机默认路径检测到 MiniMax Code 安装目录（仅校验 ~/.minimax 配置）".into());
    }

    // 2. 检查 ~/.minimax/config.yaml 里的托管网关 baseURL
    if let Some(url) = &yaml_base_url {
        if url != config::EXPECTED_MANAGED_BASE_URL {
            report.drift_items.push(format!(
                "桌面端托管网关 baseURL 已变更：预期 {}，实测 {}",
                config::EXPECTED_MANAGED_BASE_URL,
                url
            ));
        }
    }

    // 3. 检查 auth.json 结构
    if let Some(res) = auth_check {
        match res {
            Ok((schema_ver, has_client)) => {
                if let Some(ver) = schema_ver {
                    if ver != config::AUTH_SCHEMA_VERSION {
                        report.drift_items.push(format!(
                            "auth.json schemaVersion 已变更：预期 {}，实测 {}",
                            config::AUTH_SCHEMA_VERSION,
                            ver
                        ));
                    }
                }
                if !has_client {
                    report.warnings.push(format!(
                        "auth.json 中暂未找到 clientId={} 的有效登录记录",
                        config::CLIENT_ID
                    ));
                }
            }
            Err(e) => {
                report.warnings.push(format!("校验 auth.json 失败：{e}"));
            }
        }
    }

    // 4. 版本变更检测
    if let Some(ver) = &installed_version {
        if ver.trim() != baseline_version.trim() {
            report.warnings.push(format!(
                "检测到 MiniMax Code 桌面端版本变更：{} → {}",
                baseline_version, ver
            ));
        }
    }

    // 5. 汇总级别
    if !report.drift_items.is_empty() {
        report.level = DriftLevel::RiskDrift;
    } else if installed_version
        .as_deref()
        .is_some_and(|v| v.trim() != baseline_version.trim())
    {
        report.level = DriftLevel::VersionChanged;
    } else {
        report.level = DriftLevel::Safe;
    }

    report
}

/// 执行一次完整的只读桌面端版本与风控漂移检测
pub fn probe_desktop(baseline_version: &str) -> DesktopProbeReport {
    let mut installed_version: Option<String> = None;
    let mut resolver_js: Option<String> = None;

    if let Some(dir) = detect_install_dir() {
        let asar_path = dir.join("resources").join("app.asar");
        if let Ok(mut reader) = AsarReader::open(&asar_path) {
            if let Ok(pkg_txt) = reader.read_text("package.json") {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&pkg_txt) {
                    installed_version = v
                        .get("version")
                        .and_then(serde_json::Value::as_str)
                        .map(String::from);
                }
            }
            resolver_js = reader.read_text(MODEL_RESOLVER_HELPERS_PATH).ok();
        }
    }

    let yaml_info = config::load_desktop_yaml();
    let auth_path = config::auth_json_path();
    let auth_check = if auth_path.is_file() {
        Some(inspect_auth_schema(&auth_path).map_err(|e| format!("{e:#}")))
    } else {
        None
    };

    evaluate_contract(
        baseline_version,
        installed_version,
        resolver_js.as_deref(),
        yaml_info.managed_base_url,
        auth_check,
    )
}

#[cfg(test)]
mod tests {
    use super::{evaluate_contract, extract_custom_headers, extract_managed_user_agent};
    use crate::domain::risk::DriftLevel;

    const SAMPLE_RESOLVER_OK: &str = r#"
const MANAGED_PROVIDER_USER_AGENT = 'MiniMaxAgent';
const TURN_ID_HEADER = 'X-Mavis-Turn-Id';
const TURN_PHASE_HEADER = 'X-Mavis-Turn-Phase';
const headers = {
    'X-Mavis-Session-Id': input.sessionId,
    'X-Mavis-Agent-Id': input.agentId,
    'X-Mavis-Timezone-Offset': '28800',
};
"#;

    #[test]
    fn safe_when_baseline_and_headers_match() {
        assert_eq!(
            extract_managed_user_agent(SAMPLE_RESOLVER_OK).as_deref(),
            Some("MiniMaxAgent")
        );
        assert_eq!(extract_custom_headers(SAMPLE_RESOLVER_OK).len(), 5);
        let r = evaluate_contract(
            "3.1.22",
            Some("3.1.22".into()),
            Some(SAMPLE_RESOLVER_OK),
            Some("https://agent.minimax.cn/mavis/api/v1/llm/v1".into()),
            Some(Ok((Some(1), true))),
        );
        assert_eq!(r.level, DriftLevel::Safe);
        assert!(r.drift_items.is_empty());
    }

    #[test]
    fn flags_version_changed_when_only_version_bumps() {
        let r = evaluate_contract(
            "3.1.22",
            Some("3.1.23".into()),
            Some(SAMPLE_RESOLVER_OK),
            Some("https://agent.minimax.cn/mavis/api/v1/llm/v1".into()),
            Some(Ok((Some(1), true))),
        );
        assert_eq!(r.level, DriftLevel::VersionChanged);
        assert!(r.drift_items.is_empty());
        assert!(!r.warnings.is_empty());
    }

    #[test]
    fn flags_risk_drift_on_new_mavis_header_or_ua_or_url_change() {
        let mutated = format!("{SAMPLE_RESOLVER_OK}\nheaders['X-Mavis-Device-Sig'] = sig;");
        let r = evaluate_contract(
            "3.1.22",
            Some("3.2.0".into()),
            Some(&mutated),
            Some("https://agent.minimax.cn/mavis/api/v2/llm/v1".into()),
            Some(Ok((Some(2), true))),
        );
        assert_eq!(r.level, DriftLevel::RiskDrift);
        assert!(r
            .drift_items
            .iter()
            .any(|s| s.contains("X-Mavis-Device-Sig")));
        assert!(r.drift_items.iter().any(|s| s.contains("baseURL")));
        assert!(r.drift_items.iter().any(|s| s.contains("schemaVersion")));
    }
}
