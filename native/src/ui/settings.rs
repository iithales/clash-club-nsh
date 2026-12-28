pub(super) mod list;

use super::*;
use crate::config::{lan, wireguard::list as csv};
use crate::themes::SettingsItem;
use crate::{APP_NAME, DISPLAY_VERSION};
use list::Badge;

fn flag(s: State, title: &'static str, detail: &'static str, key: &'static str, app: bool) -> View {
    let get = move || {
        s.config().is_some_and(|c| {
            if app {
                c.app[key] == true
            } else {
                c.control[key] == true
            }
        })
    };
    list::item(
        title,
        detail,
        list::switch(title, get, move || {
            let patch = json!({key:!get()});
            s.change(if app {
                Change::Settings(patch)
            } else {
                Change::Set(patch)
            })
        }),
    )
}

fn nested(
    s: State,
    group: &'static str,
    key: &'static str,
    title: &'static str,
    detail: &'static str,
) -> View {
    let get = move || s.config().is_some_and(|c| c.control[group][key] == true);
    list::item(
        title,
        detail,
        list::switch(title, get, move || {
            s.change(Change::Set(json!({group:{key:!get()}})))
        }),
    )
}

fn core_picker<const N: usize>(
    s: State,
    key: &'static str,
    choices: [(&'static str, &'static str); N],
) -> View {
    list::picker(
        choices,
        move |id| s.config().is_some_and(|c| c.control[key] == id),
        move |id| s.change(Change::Set(json!({key:id}))),
        || false,
    )
}

fn edit_control(s: State) -> View {
    row()
        .flex_wrap()
        .child(button("编辑内核 YAML", move || {
            s.send(Action::Read(Document::Control))
        }))
        .child(button("查看运行配置", move || {
            s.send(Action::Read(Document::Runtime))
        }))
        .child(button("检查配置", move || s.send(Action::Check)))
}

fn smart_settings(s: State) -> View {
    view().child(dynamic(move || {
        let groups = s.status.with(|st| {
            st.as_ref()
                .map(|v| v.smart_groups.clone())
                .unwrap_or_default()
        });
        if groups.is_empty() {
            return view();
        }
        let Some(id) = s.config().map(|c| c.current().to_owned()) else {
            return view();
        };
        let mut panel = list::form().child(secondary(
            "倍率越大越优先。容差内保留原节点。实际出口请查看连接。",
        ));
        for g in groups.iter() {
            let name = string(g, "name").to_owned();
            let priority = signal(string(g, "policy-priority").to_owned());
            let tolerance = signal(g["tolerance"].as_u64().unwrap_or(0).to_string());
            let profile = id.clone();
            let reset = profile.clone();
            let key = name.clone();
            let apply = move || {
                let Ok(ms) = tolerance.get_untracked().trim().parse::<u16>() else {
                    s.error("容差应在 0 到 65535 毫秒之间".into());
                    return;
                };
                let value = priority.get_untracked();
                for pair in value.split(';').map(str::trim).filter(|p| !p.is_empty()) {
                    if !pair.rsplit_once(':').is_some_and(|(pattern, n)| {
                        !pattern.trim().is_empty()
                            && n.trim()
                                .parse::<f64>()
                                .is_ok_and(|v| v.is_finite() && v > 0.)
                    }) {
                        s.error("请使用 匹配模式:正数 格式，例如 ^East$:1.5".into());
                        return;
                    }
                }
                let policy = json!({"policy-priority":value.trim(),"tolerance":ms});
                s.change(Change::Settings(
                    json!({"smartPolicies":{(profile.clone()):{(name.clone()):policy}}}),
                ))
            };
            let restore = move || {
                s.change(Change::Settings(
                    json!({"smartPolicies":{(reset.clone()):{(key.clone()):null}}}),
                ))
            };
            panel = panel
                .child(heading(string(g, "name").to_owned()))
                .child(
                    row()
                        .child(
                            field("优先权重", "正则:倍率，多个用英文分号隔开", priority, false)
                                .flex_1(),
                        )
                        .child(field("容差 (ms)", "0", tolerance, false).w(px(108.))),
                )
                .child(
                    row()
                        .child(primary_button("应用策略", apply))
                        .child(button("恢复订阅值", restore)),
                );
        }
        list::group("Smart 组", panel)
    }))
}

pub(super) fn check_report(s: State) -> View {
    view().child(when(
        move || !s.preflight.with(String::is_empty),
        move || {
            card()
                .child(heading("最近一次分项检查"))
                .child(secondary(move || s.preflight.get()))
        },
    ))
}

fn capabilities(s: State) -> View {
    let expanded = signal(false);
    dynamic_view(move || {
        let caps = s
            .status
            .with(|v| v.as_ref().map(|v| v.capabilities.clone()))
            .unwrap_or_default();
        if !caps.is_object() {
            return view();
        }
        let mut panel = view().gap_2().child(disclosure(
            "内核能力",
            move || expanded.get(),
            move || expanded.update(|v| *v = !*v),
        ));
        if expanded.get() {
            for (title, field) in [
                ("节点", "proxyTypes"),
                ("传输", "transports"),
                ("规则", "ruleTypes"),
                ("SS 插件", "ssPlugins"),
                ("拥塞控制", "congestionControllers"),
            ] {
                panel = panel.child(secondary(format!(
                    "{title} ({})    {}",
                    array(&caps, field).len(),
                    join(&caps, field)
                )));
            }
            let features = ["mitm", "ech", "systemStack"].map(|key| {
                format!(
                    "{key}  {}",
                    if caps["features"][key] == true {
                        "支持"
                    } else {
                        "不支持"
                    }
                )
            });
            panel = panel.child(secondary(features.join("    ")));
        }
        panel
    })
}

fn maintenance(s: State) -> View {
    use crate::engine::maintenance::Maintenance::*;
    let mut actions = row().flex_wrap();
    for (title, message, operation) in [
        (
            "重置流量计数",
            "只重置当前内核的上传和下载计数。流量记录与使用画像将继续累计。",
            ResetTraffic,
        ),
        (
            "释放内存",
            "内核将尝试回收空闲内存，保留正在使用的出站会话。",
            ReleaseMemory,
        ),
        (
            "内存压力警告",
            "向内核报告警告级压力并回收缓冲池。信号持续约 60 秒，无法手动提前解除。",
            Pressure { critical: false },
        ),
        (
            "严重内存压力",
            "向内核报告严重压力。将回收资源并限制部分功能，连接可能中断。信号持续约 60 秒，无法手动提前解除。",
            Pressure { critical: true },
        ),
    ] {
        actions = actions.child(button(title, move || {
            s.confirm(title, message, Action::Maintain(operation.clone()))
        }));
    }
    list::group("内核维护", list::form().child(actions))
}

fn network_tools(s: State) -> View {
    use crate::engine::maintenance::Maintenance::*;
    let servers = signal(String::new());
    list::group(
        "DNS 与网络维护",
        list::form()
            .child(
                row()
                    .flex_wrap()
                    .child(button("清除 DNS 缓存", move || {
                        s.send(Action::Maintain(ClearDns))
                    }))
                    .child(button("重置上游连接", move || {
                        s.send(Action::Maintain(ResetResolvers))
                    }))
                    .child(button("清空 Fake IP", move || {
                        s.confirm(
                            "清空 Fake IP 映射",
                            "已缓存的地址可能暂时无法访问，应用需要重新解析域名。",
                            Action::Maintain(FlushFakeIp),
                        )
                    })),
            )
            .child(field(
                "临时系统 DNS",
                "可选，IP:端口，多个用逗号分隔",
                servers,
                false,
            ))
            .child(secondary(
                "仅通知当前内核，留空保留现有 DNS。重启内核可恢复系统自动识别。",
            ))
            .child(
                row()
                    .flex_wrap()
                    .children([false, true].map(move |interface| {
                        let label = if interface {
                            "切换网络并断开连接"
                        } else {
                            "刷新网络信息"
                        };
                        button(label, move || {
                            s.confirm(
                                label,
                                if interface {
                                    "关闭内核全部连接、重置出站会话和 DNS 缓存，并更新网络信息。"
                                } else {
                                    "刷新内核的网络接口信息、DNS 上游连接和解析缓存。"
                                },
                                Action::Maintain(Network {
                                    servers: servers.get_untracked(),
                                    interface,
                                }),
                            )
                        })
                    })),
            ),
    )
}

fn core(s: State) -> View {
    let c = s.config().unwrap();
    let node = signal(String::new());
    let ports = [
        "mixed-port",
        "port",
        "socks-port",
        "redir-port",
        "tproxy-port",
    ];
    let values = ports.map(|k| signal(c.control[k].to_string()));
    let mut listeners = row().flex_wrap();
    for (key, sig) in ports.into_iter().zip(values) {
        listeners = listeners.child(field(key, "0", sig, false).flex_1().min_w(px(100.)));
    }
    scrolled(
        stack()
            .child(list::group(
                "内核与配置",
                list::form()
                    .child(cores::status(s))
                    .child(flag(s, "Smart 自动覆写", "自动转换测速和负载均衡组", "enableSmartOverride", true))
                    .child(edit_control(s))
                    .child(capabilities(s)),
            ))
            .child(check_report(s))
            .child(when(
                move || !s.diagnostics.with(Vec::is_empty),
                move || {
                    list::group(
                        "内核运行诊断",
                        list::form()
                            .child(secondary(move || {
                                s.summary.with(|summary| format!("常驻内存    {}", bytes(summary.memory)))
                            }))
                            .child(dynamic_view(move || {
                                view().gap_2().children(s.diagnostics.get().into_iter().map(secondary))
                            })),
                    )
                },
            ))
            .child(when(
                move || s.running(),
                move || {
                    list::group(
                        "节点诊断",
                        list::form().child(
                            row()
                                .flex_wrap()
                                .child(field("节点或代理组", "运行配置中的名称", node, false).flex_1().min_w(px(148.)))
                                .child(
                                    button("查看定义", move || {
                                        s.confirm(
                                            "查看节点定义",
                                            "将显示此节点的明文配置，可能包含密码和密钥。",
                                            Action::Profile(crate::engine::profiles::Request::Definition(
                                                node.get_untracked().trim().to_owned(),
                                            )),
                                        )
                                    })
                                    .disabled(move || node.with(|n| n.trim().is_empty())),
                                )
                                .children([false, true].map(move |services| {
                                    let label = if services { "检查服务" } else { "探测出口 IP" };
                                    button(label, move || {
                                        let proxy = node.get_untracked().trim().to_owned();
                                        let target = if services {
                                            "内核内置的 13 项外部服务"
                                        } else {
                                            "外部 IP 查询服务"
                                        };
                                        s.confirm(
                                            label,
                                            format!("将通过「{proxy}」访问{target}。结果仅代表指定出口，概览页仍按实际分流探测。"),
                                            Action::Tool(crate::engine::tools::Tool::Probe { proxy, services }),
                                        );
                                    })
                                    .disabled(move || node.with(|n| n.trim().is_empty()))
                                })),
                        ),
                    )
                },
            ))
            .child(mitm::settings(s))
            .child(when(move || s.running(), move || maintenance(s)))
            .child(smart_settings(s))
            .child(list::group(
                "监听端口",
                list::form()
                    .child(secondary("端口设为 0 时关闭对应入口。"))
                    .child(listeners)
                    .child(row().child(primary_button("应用端口", move || {
                        let mut patch = json!({});
                        for (k, v) in ports.into_iter().zip(values) {
                            let Ok(n) = v.get_untracked().trim().parse::<u16>() else {
                                s.error(format!("{k} 需要 0 至 65535 的整数"));
                                return;
                            };
                            patch[k] = json!(n);
                        }
                        s.change(Change::Set(patch));
                    }))),
            ))
            .child(list::group(
                "常规",
                list::rows([
                    flag(s, "允许局域网连接", "开启后请在内核 YAML 中检查认证和来源限制", "allow-lan", false),
                    flag(s, "IPv6", "允许解析和使用 IPv6 地址", "ipv6", false),
                    flag(s, "统一延迟", "使用相同的延迟计算方式", "unified-delay", false),
                    flag(s, "TCP 并发", "同时尝试目标的多个地址", "tcp-concurrent", false),
                    list::item(
                        "进程识别",
                        "选择始终识别，可在连接页按应用筛选新连接。",
                        core_picker(
                            s,
                            "find-process-mode",
                            [("strict", "按规则"), ("always", "始终识别"), ("off", "关闭")],
                        ),
                    ),
                    list::item(
                        "日志级别",
                        "日志文件保存在数据目录的 logs/core.log，静默时停止记录。",
                        core_picker(
                            s,
                            "log-level",
                            [
                                ("debug", "调试"),
                                ("info", "信息"),
                                ("warning", "警告"),
                                ("error", "错误"),
                                ("silent", "静默"),
                            ],
                        ),
                    ),
                ]),
            )),
    )
}

fn join(v: &Value, key: &str) -> String {
    array(v, key)
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn network_switch(s: State, page: Page, title: &'static str) -> View {
    row()
        .child(secondary(move || s.feedback.switch_progress(page)))
        .child(
            list::switch(
                title,
                move || s.switch_on(page),
                move || s.toggle_switch(page),
            )
            .disabled(move || s.feedback.switches_locked()),
        )
}

fn tun_routes(s: State) -> View {
    if os() != nsh_core::platform::Os::Linux {
        return nested(s, "tun", "auto-route", "自动路由", "由 Concord 维护路由表");
    }
    let route = move || {
        s.config()
            .is_some_and(|c| c.control["tun"]["auto-route"] == true)
    };
    let redirect = move || {
        s.config()
            .is_some_and(|c| c.control["tun"]["auto-redirect"] == true)
    };
    list::rows([
        list::item(
            "自动路由",
            "关闭时同时关闭自动重定向",
            list::switch("自动路由", route, move || {
                let tun = if route() {
                    json!({"auto-route":false,"auto-redirect":false})
                } else {
                    json!({"auto-route":true})
                };
                s.change(Change::Set(json!({"tun":tun})))
            }),
        ),
        list::item(
            "自动重定向",
            "通过 nftables 或 iptables 重定向 TCP 流量，需要开启自动路由",
            list::switch("自动重定向", redirect, move || {
                s.change(Change::Set(json!({"tun":{"auto-redirect":!redirect()}})))
            })
            .disabled(move || !route() && !redirect()),
        ),
    ])
}

fn lan_routes(s: State) -> View {
    let enabled = move || s.config().is_some_and(|c| c.app[lan::AUTO] == true);
    let extend = move || s.config().is_some_and(|c| c.app[lan::EXTEND] == true);
    let protect = move || s.config().is_some_and(|c| c.app[lan::DNS] != false);
    list::rows([
        list::item(
            "自动绕过局域网",
            "开启自动路由后，让本机与直连私有网段的设备直接通信。切换网络时自动更新。",
            list::switch("自动绕过局域网", enabled, move || {
                s.change(Change::Settings(json!({(lan::AUTO):!enabled()})))
            }),
        ),
        list::item(
            "跨子网直连",
            "扩大到当前网络所在的 IPv4 私有地址段。例如在 192.168.1.x 下绕过整个 192.168.0.0/16。需要路由器允许互访。",
            list::switch("跨子网直连", extend, move || {
                s.change(Change::Settings(json!({(lan::EXTEND):!extend()})))
            })
            .disabled(move || !enabled()),
        ),
        list::item(
            "保留 DNS 接管",
            "使用内核 DNS 和 DNS 劫持时，从排除网段中留出系统 DNS 地址，包括手动添加的网段。",
            list::switch("保留 DNS 接管", protect, move || {
                s.change(Change::Settings(json!({(lan::DNS):!protect()})))
            })
            .disabled(move || !enabled()),
        ),
    ])
}

fn tun(s: State) -> View {
    let c = s.config().unwrap();
    let cfg = &c.control["tun"];
    let device = signal(string(cfg, "device").to_owned());
    let mtu = signal(
        cfg["mtu"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_default(),
    );
    let exclude = signal(join(cfg, "route-exclude-address"));
    scrolled(
        stack()
            .child(list::group(
                "TUN",
                list::rows([
                    list::item(
                        "虚拟网卡",
                        "通过虚拟网卡和系统路由接管流量",
                        network_switch(s, Page::Tun, "虚拟网卡"),
                    ),
                    list::item(
                        "拥塞控制",
                        "跟随配置时沿用订阅或内核默认值",
                        list::picker(
                            [("", "跟随配置"), ("cubic", "cubic"), ("reno", "reno"), ("bbr", "bbr")],
                            move |cc| s.config().is_some_and(|c| string(&c.control["tun"], "congestion-controller")==cc),
                            move |cc| {
                                let value = (!cc.is_empty()).then_some(cc);
                                s.change(Change::Set(json!({"tun":{"congestion-controller":value}})))
                            },
                            || false,
                        ),
                    ),
                    tun_routes(s),
                    lan_routes(s),
                    nested(s, "tun", "auto-detect-interface", "自动检测出口", "跟随默认网络接口"),
                ]),
            ))
            .child(list::group(
                "接口配置",
                list::form()
                    .child(
                        row()
                            .child(field("设备名", "设备名", device, false).flex_1())
                            .child(field("MTU", "1500", mtu, false).flex_1()),
                    )
                    .child(field("额外排除网段", "以逗号分隔的 IPv4 或 IPv6 CIDR", exclude, false))
                    .child(secondary("配置生成时会合并订阅和覆写中的排除网段。"))
                    .child(row().child(primary_button("应用设置", move || {
                        let Ok(mtu) = mtu.get_untracked().trim().parse::<u16>() else {
                            s.error("请输入有效 MTU".into());
                            return;
                        };
                        let nets = csv(&exclude.get_untracked());
                        if mtu < 576 || nets.iter().any(|n| n.parse::<ipnet::IpNet>().is_err()) {
                            s.error("请检查 MTU 和排除网段格式".into());
                            return;
                        }
                        s.change(Change::Set(
                            json!({"tun":{"device":device.get_untracked(),"mtu":mtu,"route-exclude-address":nets}}),
                        ))
                    }))),
            )),
    )
}

fn proxy(s: State) -> View {
    let c = s.config().unwrap();
    let raw = &c.app["sysProxy"];
    let bypass = signal(join(raw, "bypass"));
    let script = signal(string(raw, "pacScript").to_owned());
    let pac = move || {
        s.config()
            .is_some_and(|c| c.app["sysProxy"]["mode"] == "auto")
    };
    let locked = move || !cfg!(target_os = "macos") && s.system_proxy();
    let mode = list::picker(
        [("manual", "手动代理"), ("auto", "PAC")],
        move |key| pac() == (key == "auto"),
        move |key| s.change(Change::Settings(json!({"sysProxy":{"mode":key}}))),
        locked,
    );
    let status = dynamic_view(move || {
        if s.system_proxy() {
            list::item(
                "代理开关",
                if cfg!(target_os = "macos") {
                    "切换方式或保存配置后立即生效。"
                } else {
                    "关闭后可更改代理方式和配置。"
                },
                network_switch(s, Page::Proxy, "系统代理"),
            )
        } else if !s.config().is_some_and(|c| c.has_profile()) {
            list::item(
                "代理开关",
                "选择订阅后可用。",
                button("管理订阅", move || s.goto(Page::Profiles)),
            )
        } else if s.mixed_port().is_none() {
            list::item(
                "代理开关",
                "请在「监听端口」中将 mixed-port 设为 1 至 65535。",
                button("设置混合端口", move || s.goto(Page::Core)),
            )
        } else {
            list::item(
                "代理开关",
                "退出应用时自动关闭。",
                network_switch(s, Page::Proxy, "系统代理"),
            )
        }
    });
    scrolled(
        stack()
            .child(
                list::group(
                    "代理模式",
                    list::rows([status, list::item("方式", "", mode)]),
                )
                .child(when(
                    move || s.mixed_port().is_some(),
                    move || {
                        list::note(move || {
                            format!(
                                "代理地址   127.0.0.1:{}",
                                s.mixed_port().unwrap_or_default()
                            )
                        })
                    },
                ))
                .child(when(
                    || cfg!(target_os = "macos"),
                    || list::note("macOS 的手动代理和 PAC 由随 PKG 安装的网络服务设置。"),
                )),
            )
            .child(
                when(pac, move || {
                    list::group(
                        "PAC 自动配置",
                        list::form()
                            .child(secondary(
                                "脚本支持 %mixed-port% 占位符，留空使用内置脚本。",
                            ))
                            .child(
                                area(
                                    "PAC 脚本",
                                    "function FindProxyForURL(url, host) { … }",
                                    script,
                                )
                                .h(px(146.))
                                .flex_none(),
                            )
                            .child(
                                row().child(
                                    primary_button("保存 PAC 脚本", move || {
                                        let value = script.get_untracked();
                                        s.change(Change::Settings(
                                            json!({"sysProxy":{"pacScript":value}}),
                                        ))
                                    })
                                    .disabled(locked),
                                ),
                            ),
                    )
                })
                .otherwise(move || {
                    list::group(
                        "代理例外",
                        list::form()
                            .child(field(
                                "绕过代理的地址",
                                "用逗号分隔，留空使用默认值",
                                bypass,
                                false,
                            ))
                            .child(
                                row().child(
                                    primary_button("保存例外", move || {
                                        let value = csv(&bypass.get_untracked());
                                        s.change(Change::Settings(
                                            json!({"sysProxy":{"bypass":value}}),
                                        ))
                                    })
                                    .disabled(locked),
                                ),
                            ),
                    )
                }),
            ),
    )
}

fn dns(s: State) -> View {
    let c = s.config().unwrap();
    let nameservers = signal(join(&c.control["dns"], "nameserver"));
    let query = signal(String::new());
    let record = signal("A");
    scrolled(
        stack()
            .child(list::group(
                "DNS 覆写",
                view()
                    .child(when(
                        move || s.dns_activity.with(|idx| !idx.is_empty()),
                        move || {
                            secondary(move || {
                                s.dns_activity
                                    .with(|idx| format!("最近查询（60 秒内）\n{}", idx.recent()))
                            })
                            .pt(px(12.))
                        },
                    ))
                    .child(when(
                        move || s.status.with(|v| v.as_ref().is_some_and(|st| st.dns_guarded)),
                        || {
                            label("当前订阅提供了独立解析策略。订阅 DNS 保护已生效，内核沿用订阅的 DNS 和 hosts。")
                                .text_color(accent())
                                .pt(px(12.))
                        },
                    ))
                    .child(list::rows([
                        flag(
                            s,
                            "使用内核 DNS 设置",
                            "关闭时沿用订阅中的 DNS 和 hosts",
                            "controlDns",
                            true,
                        ),
                        nested(s, "dns", "enable", "DNS 服务", "启用 DNS 覆写时生效"),
                        nested(s, "dns", "ipv6", "IPv6 解析", "返回 AAAA 记录"),
                        flag(
                            s,
                            "使用 nameserver-policy",
                            "合并自定义解析策略",
                            "useNameserverPolicy",
                            true,
                        ),
                        flag(
                            s,
                            "停用订阅 DNS 保护",
                            "开启后允许覆盖订阅提供的解析策略，请确认配置相容",
                            "disableDnsOverrideGuard",
                            true,
                        ),
                    ]))
                    .child(list::separator())
                    .child(
                        list::form()
                            .child(field("上游 DNS", "多个服务器使用逗号分隔", nameservers, false))
                            .child(secondary(
                                "保存后替换上游列表。如需同时使用系统 DNS，请在列表中加入 system://。",
                            ))
                            .child(row().child(primary_button("保存上游 DNS", move || {
                                s.change(Change::Set(
                                    json!({"dns":{"nameserver":csv(&nameservers.get_untracked())}}),
                                ))
                            }))),
                    ),
            ))
            .child(when(move || s.running(), move || network_tools(s)))
            .child(list::group(
                "DNS 查询",
                list::form()
                    .child(
                        row()
                            .child(input_box("域名", "example.com", query, false).flex_1())
                            .children(
                                ["A", "AAAA", "CNAME", "TXT"]
                                    .map(|t| chip(t, move || record.get() == t, move || record.set(t))),
                            )
                            .child(
                                button("查询", move || {
                                    s.send(Action::DnsQuery(
                                        query.get_untracked(),
                                        record.get_untracked().to_owned(),
                                    ))
                                })
                                .disabled(move || !s.running()),
                            ),
                    )
                    .child(label(move || s.dns_result.get())),
            )),
    )
}

fn sniffer(s: State) -> View {
    scrolled(stack().child(list::group(
        "嗅探规则",
        list::rows([
            flag(
                s,
                "覆盖订阅设置",
                "关闭时使用订阅原有的 sniffer 配置",
                "controlSniff",
                true,
            ),
            nested(
                s,
                "sniffer",
                "enable",
                "启用嗅探",
                "从已接管连接中识别目标域名",
            ),
            nested(
                s,
                "sniffer",
                "parse-pure-ip",
                "处理纯 IP 连接",
                "尝试为纯 IP 请求补充域名",
            ),
            nested(
                s,
                "sniffer",
                "force-dns-mapping",
                "强制 DNS 映射",
                "处理已有映射的请求",
            ),
            nested(
                s,
                "sniffer",
                "override-destination",
                "覆盖目标地址",
                "使用识别出的域名连接目标",
            ),
        ]),
    )))
}

fn login(s: State) -> View {
    use nsh_core::element::desktop::launch_at_login;
    let value = signal(false);
    let pending = signal(true);
    spawn(async move {
        value.set(launch_at_login().await);
        pending.set(false)
    });
    list::item(
        "登录时启动",
        "由系统管理，macOS 可能需要在登录项中确认",
        list::switch(
            "登录时启动",
            move || value.get(),
            move || {
                let next = !value.get_untracked();
                pending.set(true);
                spawn(async move {
                    if let Err(e) = crate::login::set_enabled(next).await {
                        s.error(format!("更新登录项失败，{e}"))
                    }
                    value.set(launch_at_login().await);
                    pending.set(false)
                });
            },
        )
        .disabled(move || pending.get()),
    )
}

pub(super) fn updates(s: State) -> View {
    use crate::engine::update::{State as Update, release_tag_url, releases_url};
    list::group(
        "软件更新",
        view()
            .child(dynamic(move || {
                let skipped = s.config().and_then(|c| c.app["skippedUpdateTag"].as_str().map(str::to_owned)).unwrap_or_default();
                if skipped.is_empty() {
                    return view();
                }
                row()
                    .py(px(8.))
                    .gap(px(8.))
                    .child(secondary(format!("已忽略 {skipped} 的更新弹窗（下一版本将自动提示）")).flex_1().min_w(px(0.)))
                    .child(button("恢复提示", move || {
                        s.change(Change::Settings(json!({"skippedUpdateTag": ""})));
                    }))
            }))
            .child(dynamic(move || {
                let state = s.app_update.get();
                let message = match &state {
                    Update::Idle => format!("当前版本 {DISPLAY_VERSION}"),
                    Update::Checking => "正在检查 GitHub 发布页…".to_owned(),
                    Update::Current => format!("当前版本 {DISPLAY_VERSION}，暂无更新"),
                    Update::Available { tag, size, .. } => format!("{DISPLAY_VERSION} → {tag}  ·  {}", bytes(*size)),
                    Update::Manual { tag, reason, .. } => format!("发现 {tag}。{reason}"),
                    Update::Downloading(percent) => format!("正在下载更新  {percent}%"),
                    Update::Staging => "校验已通过，正在准备安装…".to_owned(),
                    Update::Ready(tag) => format!("{tag} 已就绪"),
                    Update::Installing => "正在停止内核并安装更新…".to_owned(),
                    Update::Failed(reason) => format!("更新失败。{reason}"),
                };
                let target_url = match &state {
                    Update::Available { tag, .. } | Update::Manual { tag, .. } | Update::Ready(tag) => release_tag_url(tag),
                    _ => releases_url(),
                };
                let color = if matches!(state, Update::Failed(_)) { danger() } else { ink() };
                let mut actions = row().flex_wrap();
                match state {
                    Update::Checking | Update::Downloading(_) | Update::Staging => {
                        actions = actions.child(button("取消更新", move || s.send(Action::CancelAppUpdate)));
                    }
                    Update::Ready(tag) => {
                        let (button_text, title, detail) = if cfg!(target_os = "macos") {
                            (
                                "打开安装器",
                                format!("安装 {tag} 并退出"),
                                "应用会关闭自己设置的系统代理、停止内核并退出。请在 macOS 安装器中完成更新，然后重新打开 Clash Club。订阅与设置会保留。",
                            )
                        } else {
                            (
                                "安装并重启",
                                format!("安装 {tag} 并重启"),
                                "安装时会关闭系统代理并停止内核，连接将中断。订阅与设置会保留，重启后按启动设置运行内核。",
                            )
                        };
                        actions = actions
                            .child(
                                primary_button(button_text, move || s.confirm(title.clone(), detail, Action::InstallAppUpdate(tag.clone())))
                                    .disabled(move || s.busy.get()),
                            )
                            .child(button("丢弃更新", move || s.send(Action::CancelAppUpdate)));
                    }
                    Update::Installing => {}
                    _ => {
                        if matches!(state, Update::Available { .. }) {
                            actions = actions.child(primary_button("下载更新", move || s.send(Action::DownloadAppUpdate)));
                        }
                        if matches!(state, Update::Available { .. } | Update::Manual { .. }) {
                            actions = actions.child(button("查看更新说明", move || {
                                s.panel.set(Some(Panel::AppUpdate));
                            }));
                        }
                        actions = actions.child(button("检查更新", move || s.send(Action::CheckAppUpdate)));
                    }
                }
                list::entry(
                    Badge::Blue.icon("M3 11a9 9 0 1 1 2 7M3 5v6h6M12 17V7M8 11l4-4 4 4"),
                    row()
                        .py(px(9.))
                        .flex_wrap()
                        .child(label(message).text_color(color).font_weight(FontWeight::MEDIUM).flex_1().min_w(px(200.)))
                        .child(actions.child(button("GitHub 发布页", move || {
                            let url = target_url.clone();
                            spawn(async move {
                                if !open_url(url.clone()).await {
                                    s.error(format!("无法打开浏览器，请访问 {url}"));
                                }
                            });
                        }))),
                )
            })),
    )
    .child(list::note(
        "每次启动自动检查 GitHub 正式版，发现新版本时提示。跳过仅对当前版本生效，下一版本会恢复提示。",
    ))
}

pub(super) fn update_modal(s: State) -> View {
    use crate::engine::update::{State as Update, release_tag_url, releases_url};
    let state_title = computed(move || match s.app_update.get() {
        Update::Available { tag, .. } | Update::Manual { tag, .. } => format!("发现新版本 {tag}"),
        Update::Ready(tag) => format!("{tag} 已就绪"),
        _ => "软件更新".into(),
    });

    let body = dynamic_view(move || {
        let state = s.app_update.get();
        let (summary, notes, target_url, is_error) = match &state {
            Update::Available { tag, size, notes } => (
                format!("{DISPLAY_VERSION} → {tag}  ·  {}", bytes(*size)),
                notes.clone(),
                release_tag_url(tag),
                false,
            ),
            Update::Manual { tag, reason, notes } => (
                format!("{DISPLAY_VERSION} → {tag}\n{reason}"),
                notes.clone(),
                release_tag_url(tag),
                false,
            ),
            Update::Downloading(percent) => (
                format!("正在下载更新  {percent}%"),
                String::new(),
                releases_url(),
                false,
            ),
            Update::Staging => (
                "校验已通过，正在准备安装…".into(),
                String::new(),
                releases_url(),
                false,
            ),
            Update::Ready(tag) => (
                format!("{tag} 下载并校验完成，可以开始安装。"),
                String::new(),
                release_tag_url(tag),
                false,
            ),
            Update::Installing => (
                "正在停止内核并安装更新…".into(),
                String::new(),
                releases_url(),
                false,
            ),
            Update::Failed(reason) => (
                format!("更新失败。{reason}"),
                String::new(),
                releases_url(),
                true,
            ),
            Update::Checking => (
                "正在检查 GitHub 发布页…".into(),
                String::new(),
                releases_url(),
                false,
            ),
            Update::Current => (
                format!("当前版本 {DISPLAY_VERSION}，已是最新"),
                String::new(),
                releases_url(),
                false,
            ),
            Update::Idle => (
                format!("当前版本 {DISPLAY_VERSION}"),
                String::new(),
                releases_url(),
                false,
            ),
        };

        let mut actions = row().gap(px(8.)).items_center().flex_wrap();
        match &state {
            Update::Available { tag, .. } => {
                let skip_tag = tag.clone();
                let url = target_url.clone();
                actions = actions
                    .child(button("此版本不提示", move || {
                        s.change(Change::Settings(json!({"skippedUpdateTag": skip_tag})));
                        s.close();
                    }))
                    .child(spacer())
                    .child(button("稍后提醒", move || s.close()))
                    .child(button("GitHub 发布页", move || {
                        let url = url.clone();
                        spawn(async move {
                            if !open_url(url.clone()).await {
                                s.error(format!("无法打开浏览器，请访问 {url}"));
                            }
                        });
                    }))
                    .child(primary_button("下载更新", move || {
                        s.send(Action::DownloadAppUpdate);
                    }));
            }
            Update::Manual { tag, .. } => {
                let skip_tag = tag.clone();
                let url = target_url.clone();
                actions = actions
                    .child(button("此版本不提示", move || {
                        s.change(Change::Settings(json!({"skippedUpdateTag": skip_tag})));
                        s.close();
                    }))
                    .child(spacer())
                    .child(button("稍后提醒", move || s.close()))
                    .child(primary_button("前往 GitHub 发布页", move || {
                        let url = url.clone();
                        spawn(async move {
                            if !open_url(url.clone()).await {
                                s.error(format!("无法打开浏览器，请访问 {url}"));
                            }
                        });
                    }));
            }
            Update::Checking | Update::Downloading(_) | Update::Staging => {
                actions = actions
                    .child(spacer())
                    .child(button("后台进行", move || s.close()))
                    .child(button("取消更新", move || {
                        s.send(Action::CancelAppUpdate);
                    }));
            }
            Update::Ready(tag) => {
                let tag = tag.clone();
                let (button_text, title, detail) = if cfg!(target_os = "macos") {
                    (
                        "打开安装器",
                        format!("安装 {tag} 并退出"),
                        "应用会关闭自己设置的系统代理、停止内核并退出。请在 macOS 安装器中完成更新，然后重新打开 Clash Club。订阅与设置会保留。",
                    )
                } else {
                    (
                        "安装并重启",
                        format!("安装 {tag} 并重启"),
                        "安装时会关闭系统代理并停止内核，连接将中断。订阅与设置会保留，重启后按启动设置运行内核。",
                    )
                };
                actions = actions
                    .child(spacer())
                    .child(button("稍后安装", move || s.close()))
                    .child(
                        primary_button(button_text, move || {
                            s.confirm(title.clone(), detail, Action::InstallAppUpdate(tag.clone()));
                        })
                        .disabled(move || s.busy.get()),
                    );
            }
            Update::Installing => {}
            _ => {
                actions = actions.child(spacer()).child(button("关闭", move || s.close()));
            }
        }

        let mut content = view().flex_1().min_h(px(0.)).gap(px(12.)).child(
            label(summary)
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_error { danger() } else { ink() }),
        );

        if !notes.is_empty() {
            content = content.child(
                card()
                    .flex_1()
                    .min_h(px(0.))
                    .p(px(12.))
                    .gap(px(6.))
                    .child(secondary("更新日志").text_size(px(12.)))
                    .child(
                        scrolled(label(notes).text_size(px(12.5)))
                            .flex_1()
                            .min_h(px(0.)),
                    ),
            );
        } else {
            content = content.child(spacer());
        }

        content.child(actions)
    })
    .flex_1()
    .min_h(px(0.));

    forms::content(s, state_title.get_untracked(), view(), body)
}

pub(super) fn appearance(s: State) -> View {
    list::picker(
        [("system", "跟随系统"), ("light", "浅色"), ("dark", "深色")],
        move |id| s.config().is_some_and(|c| c.app["appTheme"] == id),
        move |id| s.change(Change::Settings(json!({"appTheme":id}))),
        || false,
    )
}

fn backup(s: State) -> View {
    let location = s.status.with(|v| v.as_ref().unwrap().root.clone());
    let path = location.display().to_string();
    let directory = list::action("打开数据目录", move || {
        let path = location.clone();
        spawn(async move {
            if let Err(e) = open_path(path).await {
                s.error(e)
            }
        });
    })
    .child(list::entry(
        Badge::Blue.icon("M3 7V5h7l2 3h9v11H3ZM3 11h18"),
        list::item("打开数据目录", path, list::chevron()),
    ));
    let local = list::entry(
        Badge::Amber.icon("M3 11a9 9 0 1 1 2 7M3 5v6h6M12 7v5l3 2"),
        list::item(
            "本地备份",
            "",
            row()
                .flex_wrap()
                .child(button("导出 ZIP", move || library::backup(s)))
                .child(button("从目录导入", move || {
                    library::pick(s, "选择旧版数据目录", true, move |p| {
                        library::import(s, p)
                    })
                }))
                .child(button("从 ZIP 恢复", move || {
                    library::pick(s, "选择配置备份", false, move |p| {
                        library::import(s, p)
                    })
                })),
        ),
    );
    let cloud = list::entry(
        Badge::Teal.icon("M7 19a5 5 0 0 1-1-10 7 7 0 0 1 13 1 4.5 4.5 0 0 1-2 9H7Z"),
        list::item(
            "WebDAV",
            "",
            row()
                .flex_wrap()
                .child(button("WebDAV 设置", move || {
                    s.panel.set(Some(Panel::WebDav))
                }))
                .child(button("上传备份", move || {
                    s.confirm(
                        "上传到 WebDAV",
                        "将上传包含订阅和节点配置的备份，覆盖远程目录中的 native.zip。",
                        Action::Upload,
                    )
                }))
                .child(button("恢复备份", move || {
                    s.confirm(
                        "从 WebDAV 恢复",
                        "请确认信任备份中的脚本。将替换订阅、覆写和规则。替换前会自动备份。",
                        Action::Restore,
                    )
                })),
        ),
    );
    list::group("数据与备份", list::entries([directory, local, cloud]))
        .child(list::note("ZIP 包含订阅地址、脚本和节点密钥，请妥善保管。"))
}

fn link(s: State, page: Page) -> View {
    let title = s.themes.title(page);
    let badge = match page {
        Page::Plugins => Badge::Amber,
        Page::Themes => Badge::Teal,
        Page::ThemeSettings => Badge::Violet,
        _ => Badge::Blue,
    };
    let (action, content) = if page == Page::Themes {
        let name = s.themes.current(|p| p.name.clone());
        (
            "打开主题商店".to_owned(),
            list::item(
                title,
                "切换界面布局，导入或编写 JS 主题插件",
                row()
                    .child(secondary(name).max_w(px(170.)).truncate())
                    .child(list::chevron()),
            ),
        )
    } else {
        (
            format!("前往{title}"),
            list::item(title, "", list::chevron()),
        )
    };
    let path = if page == Page::ThemeSettings {
        Page::Settings.path()
    } else {
        s.themes.icon(page)
    };
    list::action(action, move || s.follow_card(page)).child(list::entry(badge.icon(path), content))
}

fn settings_group(item: &SettingsItem) -> Option<&'static str> {
    use crate::themes::{Destination, SettingsItem::*};
    match item {
        Appearance | Link(Destination::Builtin(Page::Themes)) => Some("外观与主题"),
        Link(_) | UserAgents => Some("功能与扩展"),
        LaunchAtLogin | AutoStartCore | TraySpeed | TrafficLogger | AutoCloseConnection => {
            Some("通用")
        }
        Updates | Mcp | Backup | About => None,
    }
}

fn settings_item(s: State, item: &SettingsItem) -> View {
    use crate::themes::{Destination, SettingsItem::*};
    match item {
        Appearance => list::entry(
            Badge::Blue.icon("M12 3a9 9 0 1 1 0 18 9 9 0 1 1 0-18ZM12 3v18M15 4v16M18 6v12"),
            list::item("外观", "", appearance(s)),
        ),
        Link(Destination::Builtin(Page::Themes)) if s.themes.current(|p| p.builtin()) => {
            list::entries([link(s, Page::Themes), link(s, Page::ThemeSettings)])
        }
        Link(destination) => link(s, s.themes.resolve(destination).expect("validated page")),
        UserAgents => user_agents::settings(s),
        LaunchAtLogin => list::entries([
            list::entry(Badge::Gray.icon("M12 2v9M7 5a9 9 0 1 0 10 0"), login(s)),
            list::entry(
                Badge::Gray.icon("M3 5h18v14H3ZM7 15h10"),
                flag(
                    s,
                    "自启动时隐藏主窗口",
                    "登录后仅在托盘运行，手动打开应用时仍显示窗口",
                    "silentStart",
                    true,
                ),
            ),
            list::entry(
                Badge::Blue.icon(Page::Proxy.path()),
                flag(
                    s,
                    "自启动时开启系统代理",
                    "登录时有订阅就启动内核，确认端口可用后开启系统代理",
                    "loginSystemProxy",
                    true,
                ),
            ),
            list::entry(
                Badge::Teal.icon(Page::Tun.path()),
                flag(
                    s,
                    "自启动时开启虚拟网卡",
                    "登录时有订阅就启动内核和 TUN，请先完成所需授权",
                    "loginTun",
                    true,
                ),
            ),
        ]),
        AutoStartCore => list::entry(
            Badge::Blue.icon("M6 4q0-1 1-1l13 8q1 1 0 2L7 21q-1 0-1-1Z"),
            flag(
                s,
                "打开应用时启动内核",
                "有订阅时自动运行，端口被占用时仍可选节点和测速",
                "autoStartCore",
                true,
            ),
        ),
        TraySpeed => list::entry(
            Badge::Teal.icon("M3 18a10 10 0 1 1 18 0H3ZM12 14l5-6M5 12h1M8 7l1 1M12 5v1"),
            flag(
                s,
                "托盘显示速率",
                "关闭窗口后仍订阅实时速率",
                "traySpeed",
                true,
            ),
        ),
        TrafficLogger => list::entry(
            Badge::Violet.icon(Page::Traffic.path()),
            flag(
                s,
                "流量记录",
                "本地明细最多保留 31 天，每日分类汇总保留 366 天",
                "enableTrafficLogger",
                true,
            ),
        ),
        AutoCloseConnection => view()
            .child(list::entry(
                Badge::Amber.icon(Page::Connections.path()),
                flag(
                    s,
                    "切换节点时关闭连接",
                    "让已有连接重新选择出口",
                    "autoCloseConnection",
                    true,
                ),
            ))
            .child(when(
                move || {
                    s.config()
                        .is_some_and(|c| c.app["autoCloseConnection"] == true)
                },
                move || {
                    view().child(list::icon_separator()).child(list::entry(
                        Badge::Gray.icon(Page::Rules.path()),
                        flag(
                            s,
                            "仅关闭对应代理组的连接",
                            "关闭此项时，切换节点会断开所有连接。",
                            "autoCloseConnectionOnlyGroup",
                            true,
                        ),
                    ))
                },
            )),
        Updates => updates(s),
        Mcp => mcp::settings(s),
        Backup => backup(s),
        About => list::group(
            "关于",
            list::entry(
                Badge::Gray.icon("M12 3a9 9 0 1 0 0 18 9 9 0 1 0 0-18ZM12 11v6M12 7h.1"),
                list::item(
                    format!("{APP_NAME}   {DISPLAY_VERSION}"),
                    "",
                    button("编辑应用 YAML", move || {
                        s.send(Action::Read(Document::App))
                    }),
                ),
            ),
        ),
    }
}

fn settings(s: State) -> View {
    let items = s.themes.current(|p| {
        p.settings_page
            .as_deref()
            .unwrap_or(crate::themes::DEFAULT_SETTINGS)
            .to_vec()
    });
    let mut body = stack().gap(px(22.));
    // Only merge adjacent rows so a theme can reorder or omit individual settings.
    for part in items.chunk_by(|a, b| settings_group(a) == settings_group(b)) {
        let content = part.iter().map(|item| settings_item(s, item));
        body = match settings_group(&part[0]) {
            Some(title) => body.child(list::group(title, list::entries(content))),
            None => body.children(content),
        };
    }
    scrolled(body)
}

pub(super) fn page(s: State, page: Page) -> View {
    match page {
        Page::Core => core(s),
        Page::Tun => tun(s),
        Page::Proxy => proxy(s),
        Page::Dns => dns(s),
        Page::Sniffer => sniffer(s),
        _ => settings(s),
    }
}
