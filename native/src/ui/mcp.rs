use super::*;
use nsh_core::element::ClipboardWrite;
use settings::list::{self, Badge};

#[derive(Clone, Copy)]
enum CopyTarget {
    Address,
    Token,
    Codex,
    Claude,
    Cursor,
    VsCode,
}

fn port(app: &Value) -> String {
    app["mcpPort"]
        .as_u64()
        .or_else(|| string(app, "mcpPort").parse().ok())
        .unwrap_or(28765)
        .to_string()
}

fn endpoint(app: &Value) -> String {
    format!("http://127.0.0.1:{}/mcp", port(app))
}

impl CopyTarget {
    fn snippet(self, app: &Value) -> String {
        let url = endpoint(app);
        let secret = string(app, "mcpToken");
        let bearer = format!("Bearer {secret}");
        let mut target = json!({"type":"http","url":url,"headers":{"Authorization":bearer}});
        let data = match self {
            Self::Address => return url,
            Self::Token => return secret.to_owned(),
            Self::Codex => {
                return format!(
                    "[mcp_servers.clash-party]\nurl = {}\nhttp_headers = {{ Authorization = {} }}\n",
                    json!(url),
                    json!(bearer)
                );
            }
            Self::Cursor => {
                target.as_object_mut().unwrap().shift_remove("type");
                json!({"mcpServers":{"clash-party":target}})
            }
            Self::Claude => json!({"mcpServers":{"clash-party":target}}),
            Self::VsCode => json!({"servers":{"clash-party":target}}),
        };
        serde_json::to_string_pretty(&data).unwrap()
    }

    fn copy(self, s: State) {
        let Some(c) = s.config().filter(|c| c.app["mcpEnabled"] == true) else {
            return;
        };
        let text = self.snippet(&c.app);
        spawn(async move {
            match set_clipboard_text(text).await {
                ClipboardWrite::Failed => s.error("无法写入系统剪贴板".into()),
                ClipboardWrite::Requested if matches!(self, Self::Address) => {
                    s.notify("已请求系统复制服务地址")
                }
                ClipboardWrite::Written if matches!(self, Self::Address) => {
                    s.notify("已复制服务地址")
                }
                ClipboardWrite::Requested => s.notify("已请求系统复制，请仅交给可信客户端"),
                ClipboardWrite::Written => s.notify("已复制，内容包含访问令牌，请仅交给可信客户端"),
            }
        });
    }
}

fn copy_menu(s: State) -> impl IntoElement {
    let item = move |target: CopyTarget, title: &'static str| {
        nsh_base::menu_item()
            .accessibility_label(title)
            .on_select(move || target.copy(s))
            .cursor_pointer()
            .h(px(32.))
            .rounded(px(7.))
            .px(px(9.))
            .justify_center()
            .hover(|v| v.bg(hover()))
            .focus_visible(|v| v.bg(hover()))
            .child(label(title))
    };
    nsh_base::menu()
        .align(Align::End)
        .offset(px(4.))
        .margin(px(8.))
        .trigger(
            row()
                .role(AccessibilityRole::Button)
                .label("复制")
                .focusable(true)
                .cursor_pointer()
                .gap(px(5.))
                .h(px(32.))
                .px(px(11.))
                .rounded(px(9.))
                .bg(inset())
                .hover(|v| v.bg(hover()))
                .focus_visible(|v| v.outline(px(2.)).outline_color(accent()))
                .child(label("复制").font_weight(FontWeight::MEDIUM))
                .child(icon("M6 9l6 6 6-6", 14., muted())),
        )
        .popup_style(|v| {
            v.w(px(224.))
                .p(px(6.))
                .rounded(px(12.))
                .bg(surface())
                .border_1()
                .border_color(border())
        })
        .child(item(CopyTarget::Address, "复制服务地址"))
        .child(item(CopyTarget::Token, "复制访问令牌"))
        .child(nsh_base::menu_separator().my(px(4.)).h(px(1.)).bg(border()))
        .child(
            secondary("配置含访问令牌，仅用于可信客户端")
                .text_size(px(11.))
                .px(px(9.))
                .py(px(5.)),
        )
        .child(item(CopyTarget::Codex, "Codex 配置"))
        .child(item(CopyTarget::Claude, "Claude Code 配置"))
        .child(item(CopyTarget::Cursor, "Cursor 配置"))
        .child(item(CopyTarget::VsCode, "VS Code 配置"))
}

fn access(s: State) -> View {
    let writes = move || {
        s.config()
            .is_some_and(|c| c.app["mcpEnabled"] == true && c.app["mcpAllowWrites"] == true)
    };
    let auto = move || writes() && s.config().is_some_and(|c| c.app["mcpAutoApprove"] == true);
    let enable = move || {
        let action = Change::Settings(json!({"mcpAllowWrites":!writes(),"mcpAutoApprove":false}));
        if writes() {
            s.change(action)
        } else {
            s.confirm_action(
                "允许 MCP 编辑和操作",
                "持有令牌的本机客户端可请求修改配置和操作内核。默认每次都需本机确认。",
                "允许 MCP 写入",
                Action::Change(action),
            )
        }
    };
    let approve = move || {
        let action = Action::Change(Change::Settings(json!({"mcpAutoApprove":!auto()})));
        if auto() {
            s.send(action)
        } else {
            s.confirm_destructive(
                "允许免确认写入",
                "持有令牌的本机客户端可直接编辑配置、重载或重启内核，不再逐次弹窗确认。",
                "允许免确认写入",
                action,
            )
        }
    };
    list::rows([
        list::item(
            "允许 MCP 编辑和操作",
            "默认只读。写入前会显示操作和目标。",
            list::switch("允许 MCP 编辑和操作", writes, enable),
        ),
        list::item(
            "MCP 操作免确认",
            "仅对已获写权限的客户端生效",
            list::switch("MCP 操作免确认", auto, approve).disabled(move || !writes()),
        ),
    ])
}

fn enable_service(s: State, port: &str, mut token: String) {
    let Some(number) = port.parse::<u16>().ok().filter(|p| *p >= 1024) else {
        s.error("MCP 端口应为 1024 至 65535".into());
        return;
    };
    let Some(c) = s.config() else { return };
    if token.is_empty() {
        token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
    }
    let mut patch = json!({"mcpEnabled":true,"mcpPort":number,"mcpToken":token});
    if c.app["mcpEnabled"] != true || string(&c.app, "mcpToken") != token {
        patch["mcpAllowWrites"] = json!(false);
        patch["mcpAutoApprove"] = json!(false);
    }
    s.change(Change::Settings(patch))
}

pub(super) fn editor(s: State) -> View {
    let c = s.config().unwrap();
    let port = signal(port(&c.app));
    let token = signal(string(&c.app, "mcpToken").to_owned());
    let save = if c.app["mcpEnabled"] == true {
        "保存连接设置"
    } else {
        "保存并启用"
    };
    forms::framed_dialog(
        s,
        "MCP 连接设置",
        move || {
            if s.saving() {
                "正在保存…".to_owned()
            } else {
                "更换令牌后需更新客户端配置并重新授权写入".to_owned()
            }
        },
        forms::submit(s, save, move || {
            enable_service(s, &port.get_untracked(), token.get_untracked())
        }),
        scrolled(
            view()
                .gap(px(12.))
                .child(field("MCP 端口", "28765", port, false))
                .child(field("访问令牌", "留空自动生成", token, true)),
        ),
    )
}

pub(super) fn settings(s: State) -> View {
    let enabled = move || s.config().is_some_and(|c| c.app["mcpEnabled"] == true);
    let toggle_service = move || {
        let Some(c) = s.config() else { return };
        if c.app["mcpEnabled"] == true {
            s.change(Change::Settings(
                json!({"mcpEnabled":false,"mcpAllowWrites":false,"mcpAutoApprove":false}),
            ))
        } else {
            enable_service(s, &port(&c.app), string(&c.app, "mcpToken").to_owned())
        }
    };
    let address = computed(move || s.config().map(|c| endpoint(&c.app)).unwrap_or_default());
    list::group(
        "MCP",
        view()
            .child(list::entry(
                Badge::Violet.icon(Page::Core.path()),
                list::item(
                    "本机 MCP 服务",
                    "仅监听 127.0.0.1，首次开启自动生成令牌",
                    list::switch("本机 MCP 服务", enabled, toggle_service),
                ),
            ))
            .child(list::icon_separator())
            .child(when(enabled, move || {
                view()
                    .child(dynamic(move || {
                        list::item("服务地址", address.get(), copy_menu(s))
                    }))
                    .child(list::separator())
            }))
            .child(
                list::action("连接设置", move || {
                    s.panel.set(Some(Panel::McpConnection))
                })
                .child(list::item("连接设置", "", list::chevron())),
            )
            .child(when(enabled, move || {
                view().child(list::separator()).child(access(s))
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_formats() {
        let app = json!({"mcpPort":"9876","mcpToken":"sample"});
        let url = "http://127.0.0.1:9876/mcp";
        assert_eq!(CopyTarget::Address.snippet(&app), url);
        assert_eq!(CopyTarget::Token.snippet(&app), "sample");
        let codex = CopyTarget::Codex.snippet(&app);
        assert!(codex.contains("[mcp_servers.clash-party]"));
        assert!(codex.contains(url) && codex.contains("Bearer sample"));
        for agent in [CopyTarget::VsCode, CopyTarget::Cursor, CopyTarget::Claude] {
            let value: Value = serde_json::from_str(&agent.snippet(&app)).unwrap();
            let entry = &value[if matches!(agent, CopyTarget::VsCode) {
                "servers"
            } else {
                "mcpServers"
            }]["clash-party"];
            assert_eq!(entry["url"], url);
            assert_eq!(
                entry.get("type").is_none(),
                matches!(agent, CopyTarget::Cursor)
            );
            assert_eq!(entry["headers"]["Authorization"], "Bearer sample");
        }
    }
}
