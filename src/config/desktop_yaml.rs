// config/desktop_yaml.rs - 只读解析 MiniMax Code 桌面端 ~/.minimax/config.yaml
use crate::config::minimax_home;

#[derive(Debug, Clone, Default)]
pub struct DesktopYamlInfo {
    pub models: Vec<String>,
    pub default_model: Option<String>,
    pub managed_base_url: Option<String>,
}

/// 从 MiniMax 桌面端 ~/.minimax/config.yaml 读取模型列表、默认模型与托管网关 baseURL
pub fn load_desktop_yaml() -> DesktopYamlInfo {
    let path = minimax_home().join("config.yaml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return DesktopYamlInfo::default();
    };
    parse_desktop_yaml(&raw)
}

/// 便捷接口：仅取模型列表与默认模型
pub fn load_desktop_models() -> (Vec<String>, Option<String>) {
    let info = load_desktop_yaml();
    (info.models, info.default_model)
}

pub(crate) fn parse_desktop_yaml(raw: &str) -> DesktopYamlInfo {
    let mut models_keys = Vec::new();
    let mut model_order = Vec::new();
    let mut whitelist = Vec::new();
    let mut default_model: Option<String> = None;
    let mut managed_base_url: Option<String> = None;

    let mut in_provider = false;
    let mut in_minimax = false;
    let mut section = ""; // "models" | "model_order" | "whitelist" | "options" | ""

    for line in raw.lines() {
        let trimmed_end = line.trim_end();
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();

        if indent == 0 {
            in_provider = trimmed == "provider:";
            in_minimax = false;
            section = "";
            if let Some(rest) = trimmed.strip_prefix("defaultModel:") {
                let val = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                let val = val.strip_prefix("minimax/").unwrap_or(val);
                if !val.is_empty() {
                    default_model = Some(val.to_string());
                }
            }
            continue;
        }

        if !in_provider {
            continue;
        }

        if indent == 2 {
            in_minimax = trimmed == "minimax:";
            section = "";
            continue;
        }

        if !in_minimax {
            continue;
        }

        if indent == 4 {
            section = match trimmed {
                "models:" => "models",
                "model_order:" => "model_order",
                "whitelist:" => "whitelist",
                "options:" => "options",
                _ => "",
            };
            continue;
        }

        if indent == 6 {
            match section {
                "models" => {
                    if let Some(key) = trimmed.strip_suffix(':') {
                        let key = key.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !key.is_empty() {
                            models_keys.push(key.to_string());
                        }
                    }
                }
                "model_order" => {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let item = item.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !item.is_empty() {
                            model_order.push(item.to_string());
                        }
                    }
                }
                "whitelist" => {
                    if let Some(item) = trimmed.strip_prefix("- ") {
                        let item = item.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !item.is_empty() {
                            whitelist.push(item.to_string());
                        }
                    }
                }
                "options" => {
                    if let Some(rest) = trimmed.strip_prefix("baseURL:") {
                        let val = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !val.is_empty() {
                            managed_base_url = Some(val.trim_end_matches('/').to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut models = Vec::new();
    for id in model_order.into_iter().chain(whitelist).chain(models_keys) {
        if !models.contains(&id) {
            models.push(id);
        }
    }
    DesktopYamlInfo {
        models,
        default_model,
        managed_base_url,
    }
}

#[cfg(test)]
mod tests {
    use super::parse_desktop_yaml;

    #[test]
    fn parses_desktop_config_yaml_models_and_base_url() {
        let sample = r#"
logLevel: info
provider:
  minimax:
    name: MiniMax
    models:
      MiniMax-M3:
        name: M3
      MiniMax-M3.1-Flash:
        name: M3.1-Flash
    model_order:
      - MiniMax-M3.1-Flash
      - MiniMax-M3
    whitelist:
      - MiniMax-M2.7-highspeed
      - MiniMax-M2.7
      - MiniMax-M3
      - MiniMax-M3.1-Flash
    options:
      baseURL: https://agent.minimax.cn/mavis/api/v1/llm/v1
defaultModel: minimax/MiniMax-M3.1-Flash
"#;
        let info = parse_desktop_yaml(sample);
        assert_eq!(
            info.models,
            vec![
                "MiniMax-M3.1-Flash",
                "MiniMax-M3",
                "MiniMax-M2.7-highspeed",
                "MiniMax-M2.7"
            ]
        );
        assert_eq!(info.default_model.as_deref(), Some("MiniMax-M3.1-Flash"));
        assert_eq!(
            info.managed_base_url.as_deref(),
            Some("https://agent.minimax.cn/mavis/api/v1/llm/v1")
        );
    }
}
