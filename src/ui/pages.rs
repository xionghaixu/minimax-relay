// ui/pages.rs - 顶部栏、运行总览（含风控漂移/熔断横幅）、运行日志与设置页面渲染
use std::time::{Duration, Instant};

use eframe::egui;

use crate::config;
use crate::domain::risk::DriftLevel;
use crate::ui::theme::{self, ACCENT, BORDER, CARD, ERR_COLOR, MUTED, OK_COLOR, TEXT, WARN_COLOR};
use crate::ui::{Action, App, Tab};

impl App {
    pub(super) fn ui_header(&mut self, ui: &mut egui::Ui) {
        let toast = self
            .toast
            .as_ref()
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(4))
            .map(|(msg, _)| msg.clone());
        let mut action: Option<Action> = None;
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("MiniMax Relay")
                    .size(17.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(18.0);
            for (tab, label) in [
                (Tab::Overview, "运行总览"),
                (Tab::Logs, "运行日志"),
                (Tab::Settings, "设置"),
            ] {
                if theme::tab_button(ui, self.tab == tab, label).clicked() {
                    self.tab = tab;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (text, color) = if self.guard_snap.block_reason.is_some() {
                    if self.guard_snap.circuit.active_block_reason().is_some() {
                        ("风控熔断 · 已暂停".to_string(), ERR_COLOR)
                    } else if self.guard_snap.probe.level == DriftLevel::RiskDrift {
                        ("协议漂移 · 已暂停".to_string(), ERR_COLOR)
                    } else {
                        ("版本待确认 · 已暂停".to_string(), WARN_COLOR)
                    }
                } else if self.starting {
                    ("启动中…".to_string(), WARN_COLOR)
                } else if self.server.is_some() {
                    (
                        format!("运行中 · {}:{}", self.config.bind, self.config.port),
                        OK_COLOR,
                    )
                } else if self.auth_error.is_some() {
                    ("凭据未就绪".to_string(), ERR_COLOR)
                } else if self.gateway_error.is_some() {
                    ("端口绑定失败".to_string(), ERR_COLOR)
                } else {
                    ("准备中".to_string(), MUTED)
                };
                theme::status_pill(ui, &text, color);
                if self.gateway_error.is_some() && !self.starting {
                    ui.add_space(6.0);
                    if theme::ghost_button(ui, "重试").clicked() {
                        action = Some(Action::RetryGateway);
                    }
                }
                if let Some(msg) = toast {
                    ui.add_space(10.0);
                    ui.label(egui::RichText::new(msg).size(11.5).color(ACCENT));
                }
            });
        });
        ui.add_space(4.0);
        ui.separator();
        if let Some(a) = action {
            self.apply(a);
        }
    }

    pub(super) fn ui_logs(&mut self, ui: &mut egui::Ui) {
        theme::page_title(ui, "运行日志", "");
        egui::Frame::NONE
            .fill(CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::same(16))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.set_min_height(ui.available_height());
                ui.horizontal(|ui| {
                    if theme::model_chip(ui, self.log_view_requests, "代理请求").clicked() {
                        self.log_view_requests = true;
                    }
                    if theme::model_chip(ui, !self.log_view_requests, "系统日志").clicked() {
                        self.log_view_requests = false;
                    }
                    ui.add_space(10.0);
                    if self.log_view_requests {
                        let count = self
                            .state
                            .as_ref()
                            .map(|s| s.snapshot_requests().len())
                            .unwrap_or(0);
                        ui.label(
                            egui::RichText::new(format!("最近 {} 条", count))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::ghost_button(ui, "清空请求").clicked() {
                                if let Some(s) = &self.state {
                                    s.clear_requests();
                                }
                            }
                        });
                    } else {
                        let all_lines = self.logs.tail(500);
                        let count = if self.log_warn_only {
                            all_lines
                                .iter()
                                .filter(|l| l.contains("WARN") || l.contains("ERROR"))
                                .count()
                        } else {
                            all_lines.len()
                        };
                        ui.label(
                            egui::RichText::new(format!("显示 {} 条", count))
                                .size(12.0)
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        ui.checkbox(&mut self.log_warn_only, "仅看警告/错误");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if theme::ghost_button(ui, "清空视图").clicked() {
                                self.logs.clear();
                            }
                        });
                    }
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);

                if self.log_view_requests {
                    let reqs = self
                        .state
                        .as_ref()
                        .map(|s| s.snapshot_requests())
                        .unwrap_or_default();
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if reqs.is_empty() {
                                ui.label(
                                    egui::RichText::new("暂无通过反代的请求")
                                        .size(12.0)
                                        .color(MUTED),
                                );
                            } else {
                                egui::Grid::new("grid_requests")
                                    .num_columns(7)
                                    .spacing([14.0, 8.0])
                                    .striped(true)
                                    .show(ui, |ui| {
                                        for h in
                                            ["时间", "端点", "模型", "模式", "状态", "耗时", "详情"]
                                        {
                                            ui.label(
                                                egui::RichText::new(h)
                                                    .size(11.5)
                                                    .strong()
                                                    .color(MUTED),
                                            );
                                        }
                                        ui.end_row();
                                        for r in &reqs {
                                            ui.label(
                                                egui::RichText::new(&r.ts)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(MUTED),
                                            );
                                            ui.label(
                                                egui::RichText::new(&r.endpoint)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(TEXT),
                                            );
                                            let m =
                                                if r.model.is_empty() { "—" } else { &r.model };
                                            ui.label(
                                                egui::RichText::new(m)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(TEXT),
                                            );
                                            ui.label(
                                                egui::RichText::new(if r.stream {
                                                    "流式"
                                                } else {
                                                    "非流式"
                                                })
                                                .size(11.5)
                                                .color(MUTED),
                                            );
                                            let st_color = if r.status == 200 {
                                                OK_COLOR
                                            } else if r.status == 429 || r.status == 402 {
                                                WARN_COLOR
                                            } else {
                                                ERR_COLOR
                                            };
                                            ui.label(
                                                egui::RichText::new(r.status.to_string())
                                                    .monospace()
                                                    .size(11.5)
                                                    .strong()
                                                    .color(st_color),
                                            );
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "{} ms",
                                                    r.duration_ms
                                                ))
                                                .monospace()
                                                .size(11.5)
                                                .color(MUTED),
                                            );
                                            let detail = if r.detail.is_empty() {
                                                "—"
                                            } else {
                                                &r.detail
                                            };
                                            ui.label(egui::RichText::new(detail).size(11.5).color(
                                                if r.status == 200 { MUTED } else { ERR_COLOR },
                                            ));
                                            ui.end_row();
                                        }
                                    });
                            }
                        });
                } else {
                    let all_lines = self.logs.tail(500);
                    let lines: Vec<String> = if self.log_warn_only {
                        all_lines
                            .into_iter()
                            .filter(|l| l.contains("WARN") || l.contains("ERROR"))
                            .collect()
                    } else {
                        all_lines
                    };
                    egui::ScrollArea::vertical()
                        .stick_to_bottom(true)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if lines.is_empty() {
                                ui.label(egui::RichText::new("暂无日志").size(12.0).color(MUTED));
                            } else {
                                for line in &lines {
                                    let color = if line.contains("ERROR") {
                                        ERR_COLOR
                                    } else if line.contains("WARN") {
                                        WARN_COLOR
                                    } else {
                                        TEXT
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(color),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                        });
                }
            });
    }

    pub(super) fn ui_overview(&mut self, ui: &mut egui::Ui) {
        let st = self.status.clone();
        let guard = self.guard_snap.clone();
        let auth_error = self.auth_error.clone();
        let gateway_error = self.gateway_error.clone();
        let base = format!("http://{}:{}", self.config.bind, self.config.port);
        let key_enabled = !self.config.local_key.trim().is_empty();
        let key = if key_enabled {
            self.config.local_key.clone()
        } else {
            "minimax-relay".to_string()
        };
        let active_model = self.config.default_model.clone();
        let mut action: Option<Action> = None;
        let mut model_changed = false;

        theme::page_title(ui, "运行总览", "");

        // 1. 运行时风控熔断横幅（40320 禁发 / HTTP 403 / 连续 429 冷却）
        if let Some(reason) = guard.circuit.active_block_reason() {
            theme::alert_banner(
                ui,
                true,
                "运行时风控熔断 · 已暂停转发",
                &[reason],
                "请先打开 MiniMax Code 桌面端检查账号与发送状态，确认正常后再手动恢复转发。",
                |ui| {
                    if theme::ghost_button(ui, "解除熔断并恢复").clicked() {
                        action = Some(Action::ClearCircuit);
                    }
                    if theme::ghost_button(ui, "重新检测桌面端").clicked() {
                        action = Some(Action::ReprobeDesktop);
                    }
                },
            );
        }

        // 2. 桌面端升级 / 协议风控漂移告警横幅
        match guard.probe.level {
            DriftLevel::RiskDrift => {
                let title = if guard.drift_bypassed {
                    "检测到桌面端协议/风控漂移（当前已临时放行）"
                } else if self.config.block_on_risk_drift {
                    "检测到桌面端协议/风控漂移 · 已自动暂停转发"
                } else {
                    "检测到桌面端协议/风控漂移（未开启自动阻断）"
                };
                theme::alert_banner(
                    ui,
                    true,
                    title,
                    &guard.probe.drift_items,
                    "MiniMax Code 桌面端可能调整了风控请求头、UA 或接口契约，请升级 minimax-relay 适配后再继续高频调用。",
                    |ui| {
                        if !guard.drift_bypassed && self.config.block_on_risk_drift {
                            if theme::danger_ghost_button(ui, "临时放行（自担风险）").clicked() {
                                action = Some(Action::BypassDrift);
                            }
                        }
                        if theme::ghost_button(ui, "重新检测").clicked() {
                            action = Some(Action::ReprobeDesktop);
                        }
                    },
                );
            }
            DriftLevel::VersionChanged => {
                let installed = guard
                    .probe
                    .installed_version
                    .as_deref()
                    .unwrap_or("unknown");
                let title = if self.config.strict_version_guard && !guard.drift_bypassed {
                    format!(
                        "检测到桌面端版本变更（{} → {}）· 严格模式已暂停转发",
                        guard.probe.baseline_version, installed
                    )
                } else {
                    format!(
                        "检测到 MiniMax 桌面端已升级：{} → {}",
                        guard.probe.baseline_version, installed
                    )
                };
                let lines = if guard.probe.warnings.is_empty() {
                    vec!["关键协议头（X-Mavis-*）、UA 与网关地址暂未发现漂移。".to_string()]
                } else {
                    guard.probe.warnings.clone()
                };
                theme::alert_banner(
                    ui,
                    false,
                    &title,
                    &lines,
                    "如确认新版本在桌面端工作正常，可点击「确认新版本」更新本地基线。",
                    |ui| {
                        if theme::primary_button(ui, "确认新版本").clicked() {
                            action = Some(Action::AckDesktopVersion);
                        }
                        if theme::ghost_button(ui, "重新检测").clicked() {
                            action = Some(Action::ReprobeDesktop);
                        }
                    },
                );
            }
            DriftLevel::Safe => {}
        }

        if let Some(err) = &auth_error {
            theme::alert_banner(
                ui,
                true,
                "未读取到桌面端凭据",
                &[err.clone()],
                "请先登录 MiniMax Code 桌面端，再点击重新读取。",
                |ui| {
                    if theme::ghost_button(ui, "重新读取凭据").clicked() {
                        action = Some(Action::ReloadAuth);
                    }
                },
            );
        }

        if let Some(err) = &gateway_error {
            theme::alert_banner(
                ui,
                true,
                "本地网关启动失败",
                &[err.clone()],
                "请检查端口是否被占用，或在设置中更换端口。",
                |ui| {
                    if theme::ghost_button(ui, "重试启动").clicked() {
                        action = Some(Action::RetryGateway);
                    }
                },
            );
        }

        theme::card(ui, "", |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("MiniMax Code 桌面端")
                        .size(16.0)
                        .strong()
                        .color(TEXT),
                );
                if let Some(ver) = &guard.probe.installed_version {
                    let (ver_text, ver_color) = match guard.probe.level {
                        DriftLevel::Safe => (format!("v{ver}"), OK_COLOR),
                        DriftLevel::VersionChanged => (format!("v{ver} · 已升级"), WARN_COLOR),
                        DriftLevel::RiskDrift => (format!("v{ver} · 协议漂移"), ERR_COLOR),
                    };
                    ui.add_space(6.0);
                    theme::badge(ui, &ver_text, ver_color);
                }
                if let Some(si) = &st.signin {
                    let (si_text, si_color) = if si.signed_today {
                        match (si.cycle_day, si.cycle_len) {
                            (Some(d), Some(l)) => (format!("今日已签 · {d}/{l}"), OK_COLOR),
                            _ => ("今日已签".to_string(), OK_COLOR),
                        }
                    } else {
                        ("今日未签".to_string(), WARN_COLOR)
                    };
                    ui.add_space(4.0);
                    theme::badge(ui, &si_text, si_color);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, "刷新").clicked() {
                        action = Some(Action::ReloadAuth);
                    }
                });
            });
            ui.add_space(12.0);
            ui.columns(4, |cols| {
                let (status_text, status_color) = if guard.block_reason.is_some() {
                    ("● 已暂停", ERR_COLOR)
                } else if auth_error.is_some() {
                    ("● 未就绪", ERR_COLOR)
                } else if self.server.is_some() {
                    ("● 正常", OK_COLOR)
                } else {
                    ("● 启动中", WARN_COLOR)
                };
                theme::metric(&mut cols[0], "状态", status_text, "", status_color);

                let (op, op_sub) = match &st.credits {
                    Some(c) => (
                        format!("{:.2}", c.op_total),
                        format!("免费 {:.0} · 购买 {:.0}", c.op_free, c.op_purchased),
                    ),
                    None => (
                        "—".to_string(),
                        if st.credits_error.is_some() {
                            "获取失败".to_string()
                        } else {
                            "获取中…".to_string()
                        },
                    ),
                };
                theme::metric(&mut cols[1], "OP 积分", &op, &op_sub, TEXT);

                let (tp_val, tp_sub) = match &st.credits {
                    Some(c) => match &c.coding_plan {
                        Some(cp) => {
                            let val = if cp.interval_unlimited {
                                "无限".to_string()
                            } else {
                                format!("{:.0}%", cp.interval_remaining_percent)
                            };
                            let reset =
                                theme::fmt_remaining((cp.interval_remains_ms / 1000) as i64);
                            let sub = if cp.weekly_unlimited {
                                format!("{reset}重置")
                            } else {
                                format!("{reset}重置 · 周余{:.0}%", cp.weekly_remaining_percent)
                            };
                            (val, sub)
                        }
                        None => {
                            let val = if c.tp_remains <= 0.0 {
                                "0M".to_string()
                            } else {
                                format!("{:.2}M", c.tp_remains / 1_000_000.0)
                            };
                            (val, "会员余量".to_string())
                        }
                    },
                    None => ("—".to_string(), "".to_string()),
                };
                theme::metric(&mut cols[2], "5小时额度", &tp_val, &tp_sub, TEXT);

                let tok_color = if st.expired { WARN_COLOR } else { TEXT };
                theme::metric(
                    &mut cols[3],
                    "令牌剩余",
                    &theme::fmt_remaining(st.token_remaining_sec),
                    if st.expired { "已过期" } else { "" },
                    tok_color,
                );
            });
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(8.0);
            let u = &st.usage_today;
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("今日用量").size(12.0).color(MUTED));
                ui.label(
                    egui::RichText::new(format!(
                        "{} 次 · {} / {} tokens · {:.2} 积分",
                        u.requests, u.in_tok, u.out_tok, u.credits_used
                    ))
                    .size(12.0)
                    .strong()
                    .color(TEXT),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(t) = st.credits_at {
                        ui.label(
                            egui::RichText::new(format!("{}s 前", t.elapsed().as_secs()))
                                .size(11.0)
                                .color(MUTED),
                        );
                    }
                });
            });
        });

        theme::card(ui, "", |ui| {
            ui.horizontal(|ui| {
                theme::field_label(ui, "模型");
                if self.desktop_models.is_empty() {
                    ui.add(theme::singleline_input(
                        &mut self.edit.default_model,
                        220.0,
                        true,
                    ));
                    if theme::ghost_button(ui, "应用").clicked() {
                        model_changed = true;
                    }
                } else {
                    egui::ComboBox::from_id_salt("model_select")
                        .selected_text(
                            egui::RichText::new(&self.edit.default_model)
                                .monospace()
                                .size(12.5),
                        )
                        .width(230.0)
                        .height(28.0)
                        .show_ui(ui, |ui| {
                            for id in &self.desktop_models {
                                let selected = self.edit.default_model == *id;
                                if ui
                                    .selectable_label(
                                        selected,
                                        egui::RichText::new(id).monospace().size(12.5),
                                    )
                                    .clicked()
                                    && !selected
                                {
                                    self.edit.default_model = id.clone();
                                    model_changed = true;
                                }
                            }
                        });
                }
                ui.add_space(4.0);
                if theme::ghost_button(ui, "复制").clicked() {
                    let m = self.edit.default_model.trim();
                    let copy_val = if m.is_empty() {
                        active_model.clone()
                    } else {
                        m.to_string()
                    };
                    action = Some(Action::Copy(copy_val));
                }
                ui.add_space(10.0);
                if ui
                    .checkbox(&mut self.edit.force_model, "覆盖客户端请求")
                    .changed()
                {
                    model_changed = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, "刷新").clicked() {
                        let (models, _) = config::load_desktop_models();
                        self.desktop_models = models;
                        self.toast = Some(("已刷新模型列表".into(), Instant::now()));
                    }
                });
            });
        });

        theme::card(ui, "", |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("本地端点")
                        .size(13.5)
                        .strong()
                        .color(TEXT),
                );
                ui.add_space(10.0);
                if theme::mini_tab(ui, self.endpoint_protocol == 0, "Anthropic 兼容").clicked() {
                    self.endpoint_protocol = 0;
                }
                if theme::mini_tab(ui, self.endpoint_protocol == 1, "OpenAI Chat").clicked() {
                    self.endpoint_protocol = 1;
                }
                if theme::mini_tab(ui, self.endpoint_protocol == 2, "OpenAI Responses").clicked() {
                    self.endpoint_protocol = 2;
                }
                let snippet = match self.endpoint_protocol {
                    0 => theme::anthropic_snippet(&base, &key, &active_model),
                    2 => theme::openai_responses_snippet(&base, &key, &active_model),
                    _ => theme::openai_chat_snippet(&base, &key, &active_model),
                };
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::ghost_button(ui, "复制配置").clicked() {
                        action = Some(Action::Copy(snippet));
                    }
                });
            });
            ui.add_space(10.0);
            let endpoint = match self.endpoint_protocol {
                0 => format!("{base}/v1/messages"),
                2 => format!("{base}/v1/responses"),
                _ => format!("{base}/v1/chat/completions"),
            };
            let ep_copy = endpoint.clone();
            ui.horizontal(|ui| {
                theme::field_label(ui, "端点");
                let w = (ui.available_width() - 80.0).max(160.0);
                let mut ep_view = endpoint.as_str();
                ui.add(theme::singleline_input(&mut ep_view, w, true));
                if theme::ghost_button(ui, "复制").clicked() {
                    action = Some(Action::Copy(ep_copy));
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                theme::field_label(ui, "密钥");
                let mut key_view = key.as_str();
                let w = (ui.available_width() - 80.0).max(160.0);
                ui.add(theme::singleline_input(&mut key_view, w, true));
                if theme::ghost_button(ui, "复制").clicked() {
                    action = Some(Action::Copy(key.clone()));
                }
            });
        });

        if let Some(err) = &st.credits_error {
            ui.label(
                egui::RichText::new(format!("额度刷新失败: {err}"))
                    .size(11.5)
                    .color(WARN_COLOR),
            );
        }

        if model_changed {
            self.save_model_policy_live();
        }
        if let Some(a) = action {
            self.apply(a);
        }
    }

    pub(super) fn ui_settings_page(&mut self, ui: &mut egui::Ui) {
        let st = self.status.clone();
        let guard = self.guard_snap.clone();
        let auth_error = self.auth_error.clone();
        let mut action: Option<Action> = None;

        theme::page_title(ui, "设置", "");

        theme::card(ui, "", |ui| {
            theme::section_title(ui, "服务与网络");
            egui::Grid::new("grid_service")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    theme::grid_label(ui, "监听地址");
                    ui.horizontal(|ui| {
                        ui.add(theme::singleline_input(&mut self.edit.bind, 160.0, true));
                        let mut lan = self.edit.bind.trim() == "0.0.0.0";
                        if ui.checkbox(&mut lan, "允许局域网 (0.0.0.0)").changed() {
                            self.edit.bind = if lan {
                                "0.0.0.0".to_string()
                            } else {
                                config::DEFAULT_BIND.to_string()
                            };
                        }
                    });
                    ui.end_row();

                    theme::grid_label(ui, "端口");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.port).range(1024..=65535u16),
                    );
                    ui.end_row();
                });

            theme::section_divider(ui);
            theme::section_title(ui, "风控与并发");
            egui::Grid::new("grid_ratelimit")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    theme::grid_label(ui, "并发上限");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.max_concurrent).range(1..=4usize),
                    );
                    ui.end_row();

                    theme::grid_label(ui, "最小间隔 (ms)");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.min_interval_ms).range(0..=10_000u64),
                    );
                    ui.end_row();

                    theme::grid_label(ui, "积分下限");
                    ui.add_sized(
                        [96.0, 28.0],
                        egui::DragValue::new(&mut self.edit.min_credits)
                            .speed(0.1)
                            .range(0.0..=10000.0f64),
                    );
                    ui.end_row();
                });
            ui.add_space(6.0);
            ui.checkbox(
                &mut self.edit.block_on_risk_drift,
                "检测到桌面端协议/风控漂移时自动暂停转发（推荐）",
            );
            ui.checkbox(
                &mut self.edit.strict_version_guard,
                "严格版本模式：桌面端升级版本号即暂停转发直至人工确认",
            );

            theme::section_divider(ui);
            theme::section_title(ui, "本地密钥");
            ui.horizontal(|ui| {
                ui.add(
                    theme::singleline_input(&mut self.edit.local_key, 300.0, true)
                        .hint_text("留空 = 不校验"),
                );
                if theme::ghost_button(ui, "随机生成").clicked() {
                    let raw = uuid::Uuid::new_v4().simple().to_string();
                    self.edit.local_key = format!("sk-minimax-{}", &raw[..20]);
                }
                if !self.edit.local_key.is_empty() && theme::ghost_button(ui, "清空").clicked() {
                    self.edit.local_key.clear();
                }
            });

            theme::section_divider(ui);
            theme::section_title(ui, "启动与托盘");
            ui.checkbox(&mut self.edit.auto_start_on_boot, "开机自启动");
            ui.checkbox(
                &mut self.edit.minimize_to_tray_on_close,
                "关闭窗口时最小化到托盘",
            );
            ui.checkbox(&mut self.edit.start_minimized, "启动时隐藏到托盘");
            ui.checkbox(
                &mut self.edit.auto_signin,
                "自动签到（每日到达设定时间后自动领取积分）",
            );
            if self.edit.auto_signin {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.label(egui::RichText::new("签到时间").size(12.0).color(MUTED));
                    ui.add(
                        theme::singleline_input(&mut self.edit.auto_signin_time, 72.0, true)
                            .hint_text("08:00"),
                    );
                    let status_text = match &st.signin {
                        Some(si) if si.signed_today => "今日已签".to_string(),
                        Some(_) => format!(
                            "今日未签，将在 {} 后自动签到",
                            config::normalize_hhmm(&self.edit.auto_signin_time)
                        ),
                        None => "等待查询签到状态".to_string(),
                    };
                    ui.label(egui::RichText::new(status_text).size(11.5).color(MUTED));
                });
            }

            theme::section_divider(ui);
            theme::section_title(ui, "桌面端凭据与版本检测");
            if let Some(err) = &auth_error {
                ui.label(
                    egui::RichText::new("未读取到桌面端凭据")
                        .color(ERR_COLOR)
                        .strong(),
                );
                ui.label(egui::RichText::new(err).size(11.5).color(MUTED));
            } else {
                egui::Grid::new("grid_auth")
                    .num_columns(2)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        theme::grid_label(ui, "账号类型");
                        ui.label(
                            egui::RichText::new("MiniMax Code 桌面端 · mcode-public").size(12.5),
                        );
                        ui.end_row();

                        theme::grid_label(ui, "桌面端版本");
                        let checked_suffix = guard
                            .probe
                            .checked_at
                            .map(|t| format!(" · {}s 前巡检", t.elapsed().as_secs()))
                            .unwrap_or_default();
                        let ver_summary = format!(
                            "{}（基线 {} · {} 个 X-Mavis 头{checked_suffix}）",
                            guard
                                .probe
                                .installed_version
                                .as_deref()
                                .unwrap_or("未检测到安装目录"),
                            guard.probe.baseline_version,
                            guard.probe.detected_headers.len(),
                        );
                        let ver_color = match guard.probe.level {
                            DriftLevel::Safe => OK_COLOR,
                            DriftLevel::VersionChanged => WARN_COLOR,
                            DriftLevel::RiskDrift => ERR_COLOR,
                        };
                        ui.label(egui::RichText::new(ver_summary).size(12.5).color(ver_color));
                        ui.end_row();

                        theme::grid_label(ui, "generation");
                        ui.label(egui::RichText::new(st.generation.to_string()).size(12.5));
                        ui.end_row();

                        theme::grid_label(ui, "令牌剩余");
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(theme::fmt_remaining(st.token_remaining_sec))
                                    .size(12.5),
                            );
                            if st.expired {
                                ui.label(
                                    egui::RichText::new("已过期，等待桌面端更新")
                                        .size(11.5)
                                        .color(WARN_COLOR),
                                );
                            }
                        });
                        ui.end_row();

                        theme::grid_label(ui, "凭据路径");
                        ui.label(
                            egui::RichText::new(config::auth_json_path().display().to_string())
                                .size(11.5)
                                .color(MUTED),
                        );
                        ui.end_row();
                    });
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if theme::ghost_button(ui, "重新读取凭据").clicked() {
                    action = Some(Action::ReloadAuth);
                }
                if theme::ghost_button(ui, "检测桌面端版本与风控").clicked() {
                    action = Some(Action::ReprobeDesktop);
                }
            });
        });

        ui.horizontal(|ui| {
            if theme::primary_button(ui, "保存配置").clicked() {
                action = Some(Action::SaveConfig);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::danger_ghost_button(ui, "退出程序").clicked() {
                    action = Some(Action::Quit);
                }
            });
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(format!("数据目录: {}", config::app_dir().display()))
                .size(11.0)
                .color(MUTED),
        );
        ui.add_space(8.0);

        if let Some(a) = action {
            self.apply(a);
        }
    }
}
