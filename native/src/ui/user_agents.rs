use super::*;
use crate::config::{subscription_merge, user_agent};

fn name(app: &Value, id: &str) -> String {
    if let Some((_, name)) = user_agent::BUILT_INS
        .into_iter()
        .find(|(key, _)| *key == id)
    {
        return name.into();
    }
    match id {
        "legacy" => "原有自定义值".into(),
        "auto" => format!("自动（FlClash v{}）", user_agent::FLCLASH_VERSION),
        _ => user_agent::preset(app, id)
            .map_or("预设不可用", |entry| string(entry, "name"))
            .into(),
    }
}

pub(super) fn string_list(item: &Value, key: &str) -> Vec<String> {
    array(item, key)
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) fn settings(s: State) -> View {
    use settings::list::{self, Badge};
    let expanded = signal(false);
    let preset = secondary(move || {
        s.config()
            .map_or_else(String::new, |c| name(&c.app, user_agent::selected(&c.app)))
    })
    .max_w(px(230.))
    .truncate();
    let toggle = list::action("管理 User-Agent", move || {
        transitions::disclosure();
        expanded.update(|v| *v = !*v)
    })
    .accessibility_state(move || nsh_core::AccessibilityState {
        expanded: Some(expanded.get()),
        ..Default::default()
    })
    .child(list::entry(
        Badge::Teal.icon("M12 3v12M7 10l5 5 5-5M4 14v5q0 2 2 2h12q2 0 2-2v-5"),
        list::item(
            "默认 User-Agent",
            "默认使用 FlClash v0.9.7，异常或仅返回链接时自动回退至 Clash Party / Mihomo",
            row().child(preset).child(
                list::chevron()
                    .rotate(move || deg(if expanded.get() { 90. } else { 0. }))
                    .transition_transform()
                    .duration(185.)
                    .ease_out(),
            ),
        ),
    ));
    view().child(toggle).child(when(
        move || expanded.get(),
        move || {
            dynamic(move || {
                let Some(c) = s.config() else { return view() };
                let pick = |id: &str, title: &str| {
                    let key = stored(id.to_owned());
                    chip(
                        title,
                        move || {
                            s.config()
                                .is_some_and(|c| key.with(|id| user_agent::selected(&c.app) == id))
                        },
                        move || s.change(Change::Settings(json!({"userAgentPreset":key.get()}))),
                    )
                };
                let auto_title = format!("自动（FlClash v{}）", user_agent::FLCLASH_VERSION);
                let mut built_ins = row()
                    .flex_wrap()
                    .child(pick("auto", &auto_title))
                    .children(user_agent::BUILT_INS.map(|(id, name)| pick(id, name)));
                if !string(&c.app, "userAgent").is_empty() {
                    built_ins = built_ins.child(pick("legacy", "原有自定义值"));
                }
                view()
                    .gap_3()
                    .pb(px(14.))
                    .child(list::icon_separator())
                    .child(built_ins)
                    .children(user_agent::saved(&c.app).iter().map(|entry| {
                        let id = string(entry, "id").to_owned();
                        let name = string(entry, "name");
                        row()
                            .flex_wrap()
                            .child(pick(&id, name))
                            .child(
                                secondary(string(entry, "value").to_owned())
                                    .flex_1()
                                    .truncate(),
                            )
                            .child(
                                button("编辑", move || {
                                    s.panel.set(Some(Panel::UserAgent(Some(id.clone()))))
                                })
                                .label(format!("编辑 User-Agent {name}")),
                            )
                    }))
                    .child(row().child(button("新增 User-Agent", move || {
                        s.panel.set(Some(Panel::UserAgent(None)))
                    })))
            })
        },
    ))
}

pub(super) fn editor(s: State, id: Option<String>) -> View {
    let config = s.config().unwrap();
    let entry = id
        .as_deref()
        .and_then(|id| user_agent::preset(&config.app, id));
    let name = signal(entry.map_or("", |entry| string(entry, "name")).to_owned());
    let value = signal(entry.map_or("", |entry| string(entry, "value")).to_owned());
    let (title, verb) = if id.is_some() {
        ("编辑 User-Agent", "保存 User-Agent")
    } else {
        ("新增 User-Agent", "添加 User-Agent")
    };
    forms::framed_dialog(
        s,
        title,
        move || {
            if s.saving() {
                "正在保存…".to_owned()
            } else {
                "保存后可在订阅来源设置中直接选用".to_owned()
            }
        },
        forms::submit(s, verb, move || {
            s.change(Change::UserAgentPreset {
                id: id.clone(),
                name: name.get_untracked(),
                value: value.get_untracked(),
            })
        }),
        view()
            .gap(px(12.))
            .child(field("预设名称", "例如供应商名称", name, false))
            .child(field("User-Agent", "例如 Mihomo", value, false)),
    )
}

pub(super) fn source_field(s: State, preset: Signal<String>, agent: Signal<String>) -> View {
    let expanded = signal(false);
    let pick = move |id: &str, title: &str| {
        let key = stored(id.to_owned());
        chip(
            title,
            move || preset.with(|current| key.with(|id| current == id)),
            move || {
                preset.set(key.get());
                expanded.set(false);
            },
        )
    };
    view()
        .gap_2()
        .child(
            row()
                .child(secondary(move || {
                    let id = preset.get();
                    if id.is_empty() {
                        "订阅 User-Agent".into()
                    } else {
                        s.config().map_or_else(String::new, |c| {
                            format!("订阅 User-Agent · {}", name(&c.app, &id))
                        })
                    }
                }))
                .child(disclosure(
                    "选择预设",
                    move || expanded.get(),
                    move || expanded.update(|open| *open = !*open),
                )),
        )
        .child(when(
            move || expanded.get(),
            move || {
                dynamic(move || {
                    let Some(c) = s.config() else { return view() };
                    row()
                        .flex_wrap()
                        .child(pick("", "输入或沿用应用设置"))
                        .children(user_agent::BUILT_INS.map(|(id, name)| pick(id, name)))
                        .children(
                            user_agent::saved(&c.app)
                                .iter()
                                .map(|entry| pick(string(entry, "id"), string(entry, "name"))),
                        )
                })
            },
        ))
        .child(when(
            move || preset.with(String::is_empty),
            move || input_box("User-Agent", "自定义，留空沿用应用设置", agent, false),
        ))
}

pub(super) fn multi_ua_field(s: State, selected: Signal<Vec<String>>, always_open: bool) -> View {
    let expanded = signal(always_open);
    let body = move || {
        dynamic(move || {
            let Some(c) = s.config() else { return view() };
            let toggle_chip = |id: &str, title: &str| {
                let key = stored(id.to_owned());
                chip(
                    title,
                    move || selected.with(|list| key.with(|id| list.iter().any(|v| v == id))),
                    move || {
                        let id = key.get();
                        selected.update(|list| {
                            if let Some(pos) = list.iter().position(|v| v == &id) {
                                list.remove(pos);
                            } else {
                                list.push(id);
                            }
                        });
                    },
                )
            };
            view()
                .gap(px(6.))
                .child(secondary(
                    "同时使用多个 UA 请求并去重整合节点，适合机场按 UA 拆分协议。留空则仅使用单个 UA。",
                ))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(user_agent::BUILT_INS.map(|(id, title)| toggle_chip(id, title)))
                        .children(
                            user_agent::saved(&c.app)
                                .iter()
                                .map(|entry| toggle_chip(string(entry, "id"), string(entry, "name"))),
                        ),
                )
        })
    };

    let quick_actions = move || {
        row()
            .gap(px(6.))
            .flex_shrink_0()
            .child(button("常用多协议组合", move || {
                selected.set(
                    subscription_merge::RECOMMENDED_MULTI_UAS
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect(),
                );
            }))
            .child(
                button("清空", move || selected.set(Vec::new()))
                    .disabled(move || selected.with(Vec::is_empty)),
            )
    };

    if always_open {
        return view()
            .gap(px(6.))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        secondary(move || {
                            let list = selected.get();
                            if list.is_empty() {
                                "多 UA 并发拉取整合 · 未开启".into()
                            } else {
                                let labels = s.config().map_or_else(String::new, |c| {
                                    list.iter()
                                        .map(|id| user_agent::label(&c.app, id))
                                        .collect::<Vec<_>>()
                                        .join("、")
                                });
                                format!("多 UA 并发拉取整合 · 已选 {} 个（{labels}）", list.len())
                            }
                        })
                        .flex_1()
                        .min_w(px(140.)),
                    )
                    .child(quick_actions()),
            )
            .child(body());
    }

    view()
        .gap_2()
        .child(
            row()
                .child(secondary(move || {
                    let list = selected.get();
                    if list.is_empty() {
                        "多 UA 并发拉取整合".into()
                    } else {
                        let labels = s.config().map_or_else(String::new, |c| {
                            list.iter()
                                .map(|id| user_agent::label(&c.app, id))
                                .collect::<Vec<_>>()
                                .join("、")
                        });
                        format!("多 UA 并发拉取 · {labels}")
                    }
                }))
                .child(disclosure(
                    "选择多个 UA",
                    move || expanded.get(),
                    move || expanded.update(|open| *open = !*open),
                )),
        )
        .child(when(
            move || expanded.get(),
            move || view().gap_2().child(body()).child(quick_actions()),
        ))
}

fn mini_step(title: String, glyph: &'static str, on_press: impl Fn() + 'static) -> View {
    control(title, on_press)
        .w(px(22.))
        .h(px(22.))
        .rounded(px(5.))
        .items_center()
        .justify_center()
        .hover(|h| h.bg(hover()))
        .child(secondary(glyph).text_size(px(11.)))
}

pub(super) fn protocol_priority_field(priority: Signal<Vec<String>>, always_open: bool) -> View {
    let expanded = signal(always_open);
    let body = move || {
        view()
            .gap_2()
            .child(secondary(
                "同一节点支持多种协议时，按以下顺序优先保留排在前面的协议（其余唯一节点仍全部保留）。",
            ))
            .child(dynamic(move || {
                let list = priority.get();
                if list.is_empty() {
                    return view().child(secondary(
                        "尚未指定协议顺序，点击下方协议按优先级依次添加。",
                    ));
                }
                let len = list.len();
                row().flex_wrap().gap(px(6.)).children(
                    list.into_iter().enumerate().map(move |(idx, proto)| {
                        let title = subscription_merge::protocol_label(&proto);
                        let move_left = proto.clone();
                        let move_right = proto.clone();
                        let remove_proto = proto.clone();
                        row()
                            .gap(px(2.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(8.))
                            .bg(tint())
                            .border_1()
                            .border_color(selected_edge())
                            .items_center()
                            .child(
                                secondary(format!("{}. {title}", idx + 1))
                                    .text_color(accent())
                                    .pr(px(2.)),
                            )
                            .children((idx > 0).then(|| {
                                mini_step(format!("前移 {move_left}"), "←", move || {
                                    priority.update(|v| {
                                        if idx > 0 && idx < v.len() {
                                            v.swap(idx, idx - 1);
                                        }
                                    });
                                })
                            }))
                            .children((idx + 1 < len).then(|| {
                                mini_step(format!("后移 {move_right}"), "→", move || {
                                    priority.update(|v| {
                                        if idx + 1 < v.len() {
                                            v.swap(idx, idx + 1);
                                        }
                                    });
                                })
                            }))
                            .child(mini_step(format!("移除 {remove_proto}"), "×", move || {
                                priority.update(|v| {
                                    if idx < v.len() {
                                        v.remove(idx);
                                    }
                                });
                            }))
                    }),
                )
            }))
            .child(dynamic(move || {
                let active = priority.get();
                let remaining: Vec<_> = subscription_merge::PROTOCOLS
                    .iter()
                    .filter(|(id, _)| !active.iter().any(|p| p == id))
                    .copied()
                    .collect();
                if remaining.is_empty() {
                    return view();
                }
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(remaining.into_iter().map(|(id, title)| {
                        let key = id.to_owned();
                        chip(
                            format!("+ {title}"),
                            || false,
                            move || {
                                let k = key.clone();
                                priority.update(|v| {
                                    if !v.contains(&k) {
                                        v.push(k);
                                    }
                                });
                            },
                        )
                    }))
            }))
    };

    let quick_actions = move || {
        row()
            .gap(px(6.))
            .flex_shrink_0()
            .child(button("推荐顺序", move || {
                priority.set(
                    subscription_merge::RECOMMENDED_PROTOCOL_PRIORITY
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect(),
                );
            }))
            .child(
                button("清空顺序", move || priority.set(Vec::new()))
                    .disabled(move || priority.with(Vec::is_empty)),
            )
    };

    if always_open {
        return view()
            .gap(px(6.))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        secondary(move || {
                            let list = priority.get();
                            if list.is_empty() {
                                "协议优先级 · 默认顺序".into()
                            } else {
                                let text = list
                                    .iter()
                                    .map(|p| subscription_merge::protocol_label(p))
                                    .collect::<Vec<_>>()
                                    .join(" > ");
                                format!("协议优先级 · {text}")
                            }
                        })
                        .flex_1()
                        .min_w(px(140.)),
                    )
                    .child(quick_actions()),
            )
            .child(body());
    }

    view()
        .gap_2()
        .child(
            row()
                .child(secondary(move || {
                    let list = priority.get();
                    if list.is_empty() {
                        "协议优先级".into()
                    } else {
                        let text = list
                            .iter()
                            .take(4)
                            .map(|p| subscription_merge::protocol_label(p))
                            .collect::<Vec<_>>()
                            .join(" > ");
                        let suffix = if list.len() > 4 { "…" } else { "" };
                        format!("协议优先级 · {text}{suffix}")
                    }
                }))
                .child(disclosure(
                    "设置顺序",
                    move || expanded.get(),
                    move || expanded.update(|open| *open = !*open),
                )),
        )
        .child(when(
            move || expanded.get(),
            move || view().gap_2().child(body()).child(quick_actions()),
        ))
}
