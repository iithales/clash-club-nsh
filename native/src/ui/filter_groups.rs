//! Dynamic Filter Proxy Groups UI:
//! - Plugins page 3rd tab (`覆写插件`): built-in dynamic filter groups + custom JS override plugins
//! - Full configuration modal (`Panel::FilterGroupEditor`)
//! - Proxies page toolbar popover & dynamic group header badges/quick actions
use super::*;
use crate::engine::{
    events::FilterGroupAction,
    filter::{
        CandidateScope, DEFAULT_TEST_URL, EmptyFallbackPolicy, FilterGroupRule,
        FilterGroupStatusSnapshot, FilterGroupType, FilterRejectBucket, GroupInsertPosition,
        ProfileGroupMeta, is_passthrough_outbound,
    },
    plugins::{BadgeTone, OVERRIDE_PLUGIN_TEMPLATE, OverridePlugin, OverrideStage, PluginAction},
    probe::{CustomServiceSpec, ServiceId, Target},
};
use nsh_base::{SelectEntry, SelectItem};
use nsh_core::file_dialog::FileFilter;
use std::collections::HashSet;
use std::rc::Rc;

const FILTER_ICON: &str = "M3 4h18l-7 8v6l-4 2v-8z";
const EDIT_ICON: &str = "M4 20l4-1L19 8l-3-3L5 16zM14 6l3 3";

const BUILTIN_SERVICE_ORDER: [Target; 14] = [
    Target::Gemini,
    Target::ChatGpt,
    Target::Claude,
    Target::Antigravity,
    Target::Google,
    Target::YouTube,
    Target::Netflix,
    Target::Disney,
    Target::Prime,
    Target::Spotify,
    Target::TikTok,
    Target::Discord,
    Target::GitHub,
    Target::Bilibili,
];

const INTERVAL_PRESETS: [(&str, u32); 6] = [
    ("仅手动", 0),
    ("30 分钟", 30),
    ("1 小时", 60),
    ("3 小时", 180),
    ("6 小时", 360),
    ("24 小时", 1440),
];

const FAILED_RECHECK_PRESETS: [(&str, u32); 4] = [
    ("同普通缓存", 0),
    ("6 小时", 360),
    ("1 天", 1440),
    ("3 天", 4320),
];

const MAX_CANDIDATES_PRESETS: [(&str, u16); 3] = [("不限 (0)", 0), ("100", 100), ("200", 200)];

fn service_display_name(id: &ServiceId, custom: &[CustomServiceSpec]) -> String {
    match id {
        ServiceId::Builtin(t) => t.name().to_owned(),
        ServiceId::Custom(slug) => custom
            .iter()
            .find(|c| c.id == *slug)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| slug.clone()),
    }
}

fn format_relative_time(ts_ms: i64) -> String {
    let elapsed_secs = (crate::config::now() - ts_ms).max(0) / 1000;
    if elapsed_secs < 60 {
        "刚刚".into()
    } else if elapsed_secs < 3600 {
        format!("{} 分钟前", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("{} 小时前", elapsed_secs / 3600)
    } else {
        format!("{} 天前", elapsed_secs / 86_400)
    }
}

fn format_interval(minutes: u32) -> String {
    if minutes == 0 {
        "仅手动".into()
    } else if minutes.is_multiple_of(60) {
        format!("每 {} 小时", minutes / 60)
    } else {
        format!("每 {minutes} 分钟")
    }
}

fn format_failed_recheck(minutes: u32) -> Option<String> {
    if minutes == 0 {
        None
    } else if minutes.is_multiple_of(1440) {
        Some(format!("淘汰 {} 天复查", minutes / 1440))
    } else if minutes.is_multiple_of(60) {
        Some(format!("淘汰 {} 小时复查", minutes / 60))
    } else {
        Some(format!("淘汰 {minutes} 分钟复查"))
    }
}

fn rule_summary(
    rule: &FilterGroupRule,
    status: Option<&FilterGroupStatusSnapshot>,
    custom: &[CustomServiceSpec],
) -> String {
    let mut parts = Vec::new();
    if rule.require_not_google_cn {
        parts.push("不送中".to_owned());
    }
    if !rule.services.is_empty() {
        let sep = if rule.match_any_service { " / " } else { " + " };
        let names = rule
            .services
            .iter()
            .map(|id| service_display_name(id, custom))
            .collect::<Vec<_>>()
            .join(sep);
        parts.push(names);
    }
    if let Some(ms) = rule.max_delay_ms {
        parts.push(format!("≤ {ms}ms"));
    }
    if let Some(risk) = rule.max_risk {
        parts.push(format!("风险 ≤ {risk}"));
    }
    parts.push(format_interval(rule.interval_minutes));
    if (rule.interval_minutes > 0 || rule.run_on_start)
        && let Some(recheck) = format_failed_recheck(rule.failed_recheck_minutes)
    {
        parts.push(recheck);
    }
    if let Some(st) = status
        && st.last_run_at > 0
    {
        parts.push(format!("上次 {}", format_relative_time(st.last_run_at)));
    }
    if rule.auto_route_services {
        parts.push("自动分流".to_owned());
    }
    if rule.attach_to_all_selectors {
        parts.push("已附加到全部手动组".to_owned());
    } else if !rule.attach_to_groups.is_empty() {
        parts.push(format!("已附加到 {}", rule.attach_to_groups.join("、")));
    } else if !rule.auto_route_services {
        parts.push("未配置分流".to_owned());
    }
    parts.join(" · ")
}

fn has_candidate_truncation(st: &FilterGroupStatusSnapshot) -> bool {
    st.total_scope_count > st.candidate_count && st.candidate_count > 0
}

fn reject_bucket_tone(bucket: &FilterRejectBucket) -> BadgeTone {
    match bucket.key.as_str() {
        "google-cn" => BadgeTone::Danger,
        "unreachable" | "high-delay" | "high-risk" => BadgeTone::Warn,
        _ => BadgeTone::Neutral,
    }
}

fn compact_reason_pill(text: String, tone: BadgeTone) -> View {
    let (bg_color, fg_color) = match tone {
        BadgeTone::Good => (ok_bg(), good()),
        BadgeTone::Warn => (tint(), accent()),
        BadgeTone::Danger => (danger_bg(), danger()),
        BadgeTone::Neutral => (inset(), muted()),
    };
    view()
        .px(px(6.))
        .py(px(1.5))
        .rounded(px(999.))
        .bg(bg_color)
        .flex_shrink_0()
        .child(
            label(text)
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg_color),
        )
}

fn reject_tags_row(status: Option<&FilterGroupStatusSnapshot>) -> Option<View> {
    let st = status?;
    if st.progress.running {
        return None;
    }
    let truncated = has_candidate_truncation(st);
    if !truncated && st.reject_summary.is_empty() {
        return None;
    }
    let mut pills = Vec::with_capacity(st.reject_summary.len() + usize::from(truncated));
    if truncated {
        pills.push(compact_reason_pill(
            format!("仅测 {}/{}", st.candidate_count, st.total_scope_count),
            BadgeTone::Warn,
        ));
    }
    for bucket in &st.reject_summary {
        if bucket.count == 0 {
            continue;
        }
        pills.push(compact_reason_pill(
            format!("{} {}", bucket.label, bucket.count),
            reject_bucket_tone(bucket),
        ));
    }
    if pills.is_empty() {
        return None;
    }
    Some(row().gap(px(5.)).flex_wrap().children(pills))
}

fn running_totals(snap: &crate::engine::filter::FilterGroupsSnapshot) -> (usize, usize) {
    snap.statuses.values().fold((0, 0), |(done, total), st| {
        if st.progress.running {
            (done + st.progress.completed, total + st.progress.total)
        } else {
            (done, total)
        }
    })
}

fn running_pill(completed: usize, total: usize) -> View {
    row()
        .gap(px(5.))
        .px(px(8.))
        .py(px(3.))
        .rounded(px(999.))
        .bg(tint())
        .items_center()
        .flex_shrink_0()
        .child(spinner(false))
        .child(
            label(format!("筛选中 {completed}/{total}"))
                .text_size(px(11.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent()),
        )
}

fn rule_status_badge(
    global_enabled: bool,
    rule_enabled: bool,
    status: Option<&FilterGroupStatusSnapshot>,
) -> View {
    if let Some(st) = status
        && st.progress.running
    {
        return running_pill(st.progress.completed, st.progress.total);
    }
    if !global_enabled || !rule_enabled {
        return plugins::badge_view("已停用".into(), BadgeTone::Neutral);
    }
    let Some(st) = status else {
        return plugins::badge_view("待筛选".into(), BadgeTone::Neutral);
    };
    if st.last_error.is_some() {
        plugins::badge_view("筛选失败".into(), BadgeTone::Danger)
    } else if st.used_fallback {
        let label = if st.matched_count == 0 {
            "0 匹配 · 回退".into()
        } else {
            format!("0 匹配 · 保留上次 ({})", st.matched_count)
        };
        plugins::badge_view(label, BadgeTone::Warn)
    } else if st.last_run_at > 0 {
        plugins::badge_view(
            format!("{}/{} 匹配", st.matched_count, st.candidate_count),
            BadgeTone::Good,
        )
    } else {
        plugins::badge_view("待筛选".into(), BadgeTone::Neutral)
    }
}

fn filter_rule_row(
    s: State,
    global_enabled: bool,
    rule: FilterGroupRule,
    status: Option<FilterGroupStatusSnapshot>,
    custom_services: &[CustomServiceSpec],
) -> View {
    let running = status.as_ref().is_some_and(|st| st.progress.running);
    let last_error = status.as_ref().and_then(|st| st.last_error.clone());
    let summary = rule_summary(&rule, status.as_ref(), custom_services);
    let badge = rule_status_badge(global_enabled, rule.enabled, status.as_ref());

    let id_run = rule.id.clone();
    let id_cancel = rule.id.clone();
    let id_edit = rule.id.clone();
    let id_del = rule.id.clone();
    let id_toggle = rule.id.clone();
    let name = rule.name.clone();
    let name_del = rule.name.clone();
    let name_del_label = rule.name.clone();
    let name_run = rule.name.clone();
    let name_edit = rule.name.clone();
    let name_toggle = rule.name.clone();
    let rule_enabled = rule.enabled;

    let mut info = view()
        .flex_1()
        .min_w(px(0.))
        .gap(px(4.))
        .child(
            row()
                .gap(px(6.))
                .items_center()
                .flex_wrap()
                .child(label(name).font_weight(FontWeight::MEDIUM).truncate())
                .child(plugins::badge_view(
                    rule.group_type.label().into(),
                    BadgeTone::Neutral,
                ))
                .child(badge),
        )
        .child(secondary(summary).text_size(px(12.)).truncate());

    if let Some(tags) = reject_tags_row(status.as_ref()) {
        info = info.child(tags);
    }

    if let Some(err) = last_error {
        info = info.child(
            label(format!("最近错误：{err}"))
                .text_size(px(11.5))
                .text_color(danger())
                .truncate(),
        );
    }

    let trigger_btn = if running {
        button("取消", move || {
            s.send(Action::filter_group(FilterGroupAction::Cancel(Some(
                id_cancel.clone(),
            ))));
        })
        .label(format!("取消筛选 {name_run}"))
    } else {
        button("立即筛选", move || {
            s.send(Action::filter_group(FilterGroupAction::Run(id_run.clone())));
        })
        .label(format!("立即筛选 {name_run}"))
        .disabled(move || !s.running() || !global_enabled || !rule_enabled)
    };

    let actions = row()
        .gap(px(6.))
        .items_center()
        .flex_shrink_0()
        .child(trigger_btn)
        .child(
            button("编辑", move || {
                s.panel
                    .set(Some(Panel::FilterGroupEditor(Some(id_edit.clone()))));
            })
            .label(format!("编辑筛选组 {name_edit}")),
        )
        .child(
            button("删除", move || {
                s.confirm_destructive(
                    format!("删除「{name_del}」"),
                    "将永久删除该定时筛选代理组及其本地筛选缓存，无法撤销。",
                    "删除筛选组",
                    Action::filter_group(FilterGroupAction::Remove(id_del.clone())),
                );
            })
            .label(format!("删除筛选组 {name_del_label}"))
            .disabled(move || s.busy.get()),
        )
        .child(
            toggle(
                "切换筛选组",
                move || rule_enabled,
                move || {
                    s.send(Action::filter_group(FilterGroupAction::Toggle(
                        id_toggle.clone(),
                        !rule_enabled,
                    )));
                },
            )
            .label(format!("切换筛选组 {name_toggle}"))
            .disabled(move || s.busy.get()),
        );

    row()
        .py(px(10.))
        .gap(px(12.))
        .items_center()
        .child(info)
        .child(actions)
}

fn dynamic_filter_card(s: State) -> View {
    dynamic_view(move || {
        let snap = s.filter_groups.get();
        let custom_services = s.custom_services.get();
        let enabled = snap.enabled;
        let any_running = snap.any_running();
        let rule_count = snap.rules.len();

        let status_badge = if any_running {
            let (done, total) = running_totals(&snap);
            running_pill(done, total)
        } else if enabled {
            plugins::badge_view(format!("已启用 · {rule_count} 个筛选组"), BadgeTone::Good)
        } else {
            plugins::badge_view("已停用".into(), BadgeTone::Neutral)
        };

        let mut right = row().gap(px(8.)).items_center().flex_shrink_0();
        if rule_count > 0 {
            if any_running {
                right = right.child(button("取消筛选", move || {
                    s.send(Action::filter_group(FilterGroupAction::Cancel(None)));
                }));
            } else {
                right = right.child(
                    button("全部筛选", move || {
                        s.send(Action::filter_group(FilterGroupAction::RunAll));
                    })
                    .disabled(move || !s.running() || !enabled),
                );
            }
        }
        right = right
            .child(
                primary_button("新建筛选组", move || {
                    s.panel.set(Some(Panel::FilterGroupEditor(None)));
                })
                .disabled(move || s.busy.get()),
            )
            .child(
                toggle(
                    "启用定时筛选代理组",
                    move || s.filter_groups.get().enabled,
                    move || {
                        let next = !s.filter_groups.get_untracked().enabled;
                        s.send(Action::filter_group(FilterGroupAction::ToggleGlobal(next)));
                    },
                )
                .disabled(move || s.busy.get()),
            );

        let mut box_card = card().p(px(16.)).gap(px(12.)).child(
            row()
                .gap(px(12.))
                .items_center()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(4.))
                        .child(
                            row()
                                .gap(px(8.))
                                .items_center()
                                .flex_wrap()
                                .child(heading("定时筛选代理组"))
                                .child(plugins::badge_view("内置".into(), BadgeTone::Neutral))
                                .child(status_badge),
                        )
                        .child(secondary(
                            "定时通过独立探测池并行检测节点 Google 送中与内置/自定义服务解锁状态，自动生成并热更新代理组（同步显示于「覆写」页插件托管区）。",
                        )),
                )
                .child(right),
        );

        box_card = box_card.child(view().h(px(1.)).bg(border()));

        if snap.rules.is_empty() {
            box_card = box_card.child(
                view()
                    .gap(px(10.))
                    .py(px(6.))
                    .child(secondary(
                        "尚未创建定时筛选代理组。可一键创建推荐的「AI 严选」分组（过滤 Google 送中节点并保留支持 Gemini + ChatGPT + Claude 的节点），或按需自定义条件。",
                    ))
                    .child(
                        row()
                            .gap(px(8.))
                            .flex_wrap()
                            .child(
                                primary_button(
                                    "一键创建「AI 严选（不送中 + Gemini + ChatGPT + Claude）」",
                                    move || {
                                        s.send(Action::filter_group(
                                            FilterGroupAction::SaveAndRun(
                                                FilterGroupRule::ai_clean_preset(),
                                            ),
                                        ));
                                    },
                                )
                                .disabled(move || s.busy.get()),
                            )
                            .child(
                                button("自定义新建", move || {
                                    s.panel.set(Some(Panel::FilterGroupEditor(None)));
                                })
                                .disabled(move || s.busy.get()),
                            ),
                    ),
            );
        } else {
            let mut list = view().gap(px(2.));
            for (idx, rule) in snap.rules.iter().cloned().enumerate() {
                if idx > 0 {
                    list = list.child(view().h(px(1.)).bg(border()));
                }
                let st = snap.statuses.get(&rule.id).cloned();
                list = list.child(filter_rule_row(s, enabled, rule, st, &custom_services));
            }
            box_card = box_card.child(list);
        }

        box_card
    })
}

fn override_plugin_row(s: State, plugin: OverridePlugin) -> View {
    let id_preview = plugin.id.clone();
    let id_remove = plugin.id.clone();
    let id_toggle = plugin.id.clone();
    let enabled = plugin.enabled;
    let name = plugin.name.clone();
    let name_del = plugin.name.clone();
    let name_toggle = plugin.name.clone();
    let desc = if plugin.description.is_empty() {
        format!("ID: {}", plugin.id)
    } else {
        plugin.description.clone()
    };
    let stage_text = match plugin.stage {
        OverrideStage::Pre => "前置",
        OverrideStage::Post => "后置",
    };
    let scope_text = if plugin.global {
        "全局".to_owned()
    } else if plugin.profile_ids.is_empty() {
        "未绑定订阅".to_owned()
    } else {
        format!("指定订阅 ({})", plugin.profile_ids.len())
    };

    let actions = row()
        .gap(px(8.))
        .items_center()
        .flex_shrink_0()
        .child(
            button("查看生成", move || {
                s.send(Action::Plugin(PluginAction::PreviewManagedOverride(
                    id_preview.clone(),
                )));
            })
            .disabled(move || s.busy.get() || !s.has_profile()),
        )
        .child(
            button("删除", move || {
                s.confirm_destructive(
                    format!("删除「{name_del}」"),
                    "将删除应用内保存的覆写插件并触发配置重载，无法撤销。外部原始 .js 文件不受影响。",
                    "删除覆写插件",
                    Action::Plugin(PluginAction::RemoveOverridePlugin(id_remove.clone())),
                );
            })
            .disabled(move || s.busy.get()),
        )
        .child(
            toggle(
                "切换覆写插件",
                move || enabled,
                move || {
                    s.send(Action::Plugin(PluginAction::ToggleOverridePlugin(
                        id_toggle.clone(),
                        !enabled,
                    )));
                },
            )
            .label(format!("切换覆写插件 {name_toggle}"))
            .disabled(move || s.busy.get()),
        );

    row()
        .py(px(10.))
        .gap(px(12.))
        .items_center()
        .child(
            view()
                .flex_1()
                .min_w(px(0.))
                .gap(px(3.))
                .child(
                    row()
                        .gap(px(6.))
                        .items_center()
                        .flex_wrap()
                        .child(label(name).font_weight(FontWeight::MEDIUM).truncate())
                        .child(plugins::badge_view("自定义 JS".into(), BadgeTone::Good))
                        .child(plugins::badge_view(stage_text.into(), BadgeTone::Neutral))
                        .child(plugins::badge_view(scope_text, BadgeTone::Neutral)),
                )
                .child(secondary(desc).text_size(px(12.)).truncate()),
        )
        .child(actions)
}

pub(super) fn plugins_tab(s: State) -> View {
    let header = card().p(px(16.)).gap(px(10.)).child(
        row()
            .gap(px(12.))
            .items_center()
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(4.))
                    .child(heading("覆写插件与定时筛选"))
                    .child(secondary(
                        "支持插件贡献的托管覆写（defineOverridePlugin）与内置定时筛选代理组，常规 JS 覆写亦可通过 main(config, ctx) 同步只读查询节点探测缓存。支持点击导入或直接拖入 .js 脚本。",
                    )),
            )
            .child(
                row()
                    .gap(px(8.))
                    .flex_shrink_0()
                    .child(button("复制覆写模板", move || {
                        spawn(async move {
                            match set_clipboard_text(OVERRIDE_PLUGIN_TEMPLATE.to_owned()).await {
                                ClipboardWrite::Failed => s.error("无法写入系统剪贴板".into()),
                                ClipboardWrite::Requested => {
                                    s.notify("已请求复制 JS 覆写插件模板")
                                }
                                ClipboardWrite::Written => s.notify(
                                    "已复制 JS 覆写插件模板，保存为 .js 后即可导入或拖入本页",
                                ),
                            }
                        });
                    }))
                    .child(
                        primary_button("导入覆写插件", move || {
                            spawn(async move {
                                if let Ok(Some(path)) = file_dialog()
                                    .title("选择覆写插件 (.js)")
                                    .filter(FileFilter::new("js", ["js"]))
                                    .open_file()
                                    .await
                                {
                                    s.send(Action::Plugin(PluginAction::ImportOverridePlugin(
                                        path,
                                    )));
                                }
                            });
                        })
                        .disabled(move || s.busy.get()),
                    ),
            ),
    );

    let custom_list = dynamic(move || {
        let items = s.plugins.get().override_plugins.clone();
        let mut custom_card = card()
            .p(px(16.))
            .gap(px(2.))
            .child(secondary("自定义覆写插件").text_size(px(12.)).mb(px(4.)));
        if items.is_empty() {
            let show_api = signal(false);
            custom_card = custom_card.child(
                view()
                    .py(px(8.))
                    .gap(px(6.))
                    .child(secondary(
                        "尚未导入自定义覆写插件。可导入或拖入 .js 脚本，利用节点探测缓存动态编排代理组，并在「覆写」页统一启停与调整作用域。",
                    ))
                    .child(row().child(disclosure(
                        "脚本接口格式参考",
                        move || show_api.get(),
                        move || show_api.update(|v| *v = !*v),
                    )))
                    .child(when(
                        move || show_api.get(),
                        || {
                            secondary(
                                "defineOverridePlugin({ id, name, description, stage: 'pre' | 'post', apply(config, ctx) { return config; } })",
                            )
                            .font_family("monospace")
                            .text_size(px(11.5))
                        },
                    )),
            );
        } else {
            for (idx, plugin) in items.into_iter().enumerate() {
                if idx > 0 {
                    custom_card = custom_card.child(view().h(px(1.)).bg(border()));
                }
                custom_card = custom_card.child(override_plugin_row(s, plugin));
            }
        }
        custom_card
    });

    view()
        .gap(px(12.))
        .child(header)
        .child(dynamic_filter_card(s))
        .child(custom_list)
}

fn available_proxy_groups(
    s: State,
    exclude: &str,
) -> (Vec<ProfileGroupMeta>, Vec<ProfileGroupMeta>) {
    let snap = s.filter_groups.get();
    let dynamic_names: HashSet<&str> = snap
        .rules
        .iter()
        .map(|r| r.name.as_str())
        .chain((!exclude.is_empty()).then_some(exclude))
        .collect();

    let source: Vec<ProfileGroupMeta> = if !snap.profile_groups.is_empty() {
        snap.profile_groups.clone()
    } else {
        s.groups.with(|model| {
            model
                .visible_groups(true)
                .into_iter()
                .filter_map(|name| {
                    let proxy = model.proxies.get(&name)?;
                    let leading_passthrough = proxy
                        .all
                        .first()
                        .is_some_and(|first| is_passthrough_outbound(first));
                    Some(ProfileGroupMeta {
                        name,
                        kind: proxy.kind.clone(),
                        hidden: proxy.hidden,
                        leading_passthrough,
                    })
                })
                .collect()
        })
    };

    let mut all = Vec::new();
    let mut selectors = Vec::new();
    for g in source {
        if g.name == exclude || g.name.eq_ignore_ascii_case("GLOBAL") {
            continue;
        }
        if !g.hidden && g.is_selector() && !dynamic_names.contains(g.name.as_str()) {
            selectors.push(g.clone());
        }
        all.push(g);
    }
    (all, selectors)
}

fn available_proxy_providers(s: State) -> Vec<String> {
    let from_profile = s.filter_groups.with(|snap| snap.profile_providers.clone());
    if !from_profile.is_empty() {
        return from_profile;
    }
    s.providers
        .get()
        .iter()
        .filter(|p| p.kind.eq_ignore_ascii_case("proxies"))
        .map(|p| p.name.clone())
        .collect()
}

fn push_unique_string(list: Signal<Vec<String>>, value: String) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    let val = trimmed.to_owned();
    list.update(|items| {
        if !items.iter().any(|v| v == &val) {
            items.push(val);
        }
    });
}

fn remove_string_item(list: Signal<Vec<String>>, value: &str) {
    list.update(|items| {
        if let Some(pos) = items.iter().position(|v| v == value) {
            items.remove(pos);
        }
    });
}

fn add_string_item(list: Signal<Vec<String>>, input: Signal<String>) {
    let raw = input.get_untracked();
    push_unique_string(list, raw);
    input.set(String::new());
}

fn multi_select_picker(
    title: &'static str,
    placeholder: impl Fn() -> String + 'static,
    choices: impl Fn() -> Vec<SelectItem> + 'static,
    on_pick: impl Fn(String) + 'static,
) -> View {
    let items = computed(choices);
    let trigger = row()
        .bg(style::canvas())
        .border_1()
        .border_color(outline())
        .rounded(px(8.))
        .h(px(38.))
        .px(px(10.))
        .hover(|h| h.bg(hover()))
        .focus_within(|s| s.border_color(accent()))
        .child(
            label(placeholder)
                .text_color(move || {
                    if items.with(Vec::is_empty) {
                        muted()
                    } else {
                        ink()
                    }
                })
                .flex_1()
                .truncate(),
        )
        .child(icon("M6 9l6 6 6-6", 15., muted()));
    view().child(
        nsh_base::select()
            .items(move || items.get())
            .disabled(move || items.with(Vec::is_empty))
            .value(|| None)
            .searchable(true)
            .cover(false)
            .search_placeholder("搜索…")
            .search_accessibility_label(format!("搜索{title}"))
            .accessibility_label(title)
            .trigger(trigger)
            .popup_class("bg-popover border border-border rounded-lg p-1 max-h-[320px]")
            .search_class("h-[34px] px-2 text-[13px] text-foreground")
            .item_class(
                "h-[34px] justify-center rounded-md px-2 focus:bg-accent hover:bg-secondary",
            )
            .empty(secondary("没有匹配项"))
            .render_item(|e: &SelectEntry| label(e.title.clone()).truncate())
            .on_change(move |v: &Option<SharedString>| {
                if let Some(v) = v {
                    on_pick(v.to_string());
                }
            }),
    )
}

fn selected_tags_row(list: Signal<Vec<String>>, remove_prefix: &'static str) -> View {
    dynamic_view(move || {
        let items = list.get();
        if items.is_empty() {
            return view();
        }
        row()
            .flex_wrap()
            .gap(px(6.))
            .children(items.into_iter().map(|item| {
                let key = stored(item.clone());
                chip(
                    format!("{item} ×"),
                    || true,
                    move || key.with(|k| remove_string_item(list, k)),
                )
                .label(format!("{remove_prefix} {item}"))
            }))
    })
}

fn parse_opt_u32(raw: &str, name: &str) -> Result<Option<u32>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u32>()
        .map(Some)
        .map_err(|_| format!("{name}需要填写非负整数"))
}

fn parse_opt_u16(raw: &str, name: &str) -> Result<Option<u16>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u16>()
        .map(Some)
        .map_err(|_| format!("{name}需要填写有效整数"))
}

fn parse_opt_u8(raw: &str, name: &str) -> Result<Option<u8>, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u8>()
        .map(Some)
        .map_err(|_| format!("{name}需要填写 0–100 的整数"))
}

fn parse_req_u32(raw: &str, name: &str) -> Result<u32, String> {
    raw.trim()
        .parse::<u32>()
        .map_err(|_| format!("请为{name}填写有效整数"))
}

fn parse_req_u16(raw: &str, name: &str) -> Result<u16, String> {
    raw.trim()
        .parse::<u16>()
        .map_err(|_| format!("请为{name}填写有效整数"))
}

fn parse_req_u8(raw: &str, name: &str) -> Result<u8, String> {
    raw.trim()
        .parse::<u8>()
        .map_err(|_| format!("请为{name}填写有效整数"))
}

pub(super) fn editor_panel(s: State, id: Option<String>) -> View {
    let is_edit = id.is_some();
    let title = if is_edit {
        "编辑定时筛选代理组"
    } else {
        "新建定时筛选代理组"
    };

    let initial = if let Some(edit_id) = &id {
        let Some(found) = s
            .filter_groups
            .get_untracked()
            .rules
            .iter()
            .find(|r| r.id == *edit_id)
            .cloned()
        else {
            return forms::content(s, title, view(), secondary("该定时筛选代理组已删除"));
        };
        found
    } else {
        let mut preset = FilterGroupRule::ai_clean_preset();
        preset.id = String::new();
        preset
    };

    let preserved = stored(initial.clone());
    let name = signal(initial.name.clone());
    let enabled = signal(initial.enabled);
    let group_type = signal(initial.group_type);
    let test_url = signal(initial.test_url.clone().unwrap_or_default());
    let test_interval = signal(
        initial
            .test_interval
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    let tolerance = signal(initial.tolerance.map(|v| v.to_string()).unwrap_or_default());

    let (init_pos_kind, init_after_group) = match &initial.insert_position {
        GroupInsertPosition::Top => (0u8, String::new()),
        GroupInsertPosition::Bottom => (1u8, String::new()),
        GroupInsertPosition::After { group } => (2u8, group.clone()),
    };
    let insert_pos_kind = signal(init_pos_kind);
    let after_group = signal(init_after_group);

    let attach_to_all_selectors = signal(initial.attach_to_all_selectors);
    let attach_to_groups = signal(initial.attach_to_groups.clone());
    let attach_input = signal(String::new());
    let auto_route_services = signal(initial.auto_route_services);

    let require_not_google_cn = signal(initial.require_not_google_cn);
    let match_any_service = signal(initial.match_any_service);
    let selected_services = signal(initial.services.clone());
    let accept_reachable = signal(initial.accept_reachable);
    let max_delay_ms = signal(
        initial
            .max_delay_ms
            .map(|v| v.to_string())
            .unwrap_or_default(),
    );
    let max_risk = signal(initial.max_risk.map(|v| v.to_string()).unwrap_or_default());

    let (init_scope_kind, init_scope_groups, init_scope_providers) = match &initial.scope {
        CandidateScope::AllNodes => (0u8, Vec::new(), Vec::new()),
        CandidateScope::Groups { names } => (1u8, names.clone(), Vec::new()),
        CandidateScope::Providers { names } => (2u8, Vec::new(), names.clone()),
    };
    let scope_kind = signal(init_scope_kind);
    let scope_groups = signal(init_scope_groups);
    let scope_group_input = signal(String::new());
    let scope_providers = signal(init_scope_providers);
    let scope_provider_input = signal(String::new());
    let exclude_info_nodes = signal(initial.exclude_info_nodes);
    let include_regex = signal(initial.include_regex.clone().unwrap_or_default());
    let exclude_regex = signal(initial.exclude_regex.clone().unwrap_or_default());

    let interval_minutes = signal(initial.interval_minutes.to_string());
    let run_on_start = signal(initial.run_on_start);
    let advanced = signal(false);

    let current_profile_id = s
        .config()
        .map(|c| c.current().to_owned())
        .unwrap_or_default();
    let current_profile_name = s
        .config()
        .and_then(|c| {
            c.item(Kind::Profile, c.current())
                .ok()
                .map(|v| string(v, "name").to_owned())
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "当前订阅".into());
    let profile_chip_title = if !initial.profile_ids.is_empty()
        && (initial.profile_ids.len() != 1 || initial.profile_ids[0] != current_profile_id)
    {
        let cfg = s.config();
        let names = initial
            .profile_ids
            .iter()
            .map(|pid| {
                cfg.as_ref()
                    .and_then(|c| c.item(Kind::Profile, pid).ok())
                    .map(|v| string(v, "name").to_owned())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| pid.clone())
            })
            .collect::<Vec<_>>()
            .join("、");
        format!("仅指定订阅（{names}）")
    } else {
        format!("仅当前订阅（{current_profile_name}）")
    };
    let only_current_profile = signal(!initial.profile_ids.is_empty());
    let probe_concurrency = signal(initial.probe_concurrency.to_string());
    let cache_ttl_minutes = signal(initial.cache_ttl_minutes.to_string());
    let failed_recheck_minutes = signal(initial.failed_recheck_minutes.to_string());
    let max_candidates = signal(initial.max_candidates.to_string());
    let fail_threshold = signal(initial.fail_threshold.to_string());

    let (init_fb_kind, init_fb_target) = match &initial.empty_fallback {
        EmptyFallbackPolicy::KeepLast => (0u8, "DIRECT".to_owned()),
        EmptyFallbackPolicy::AllCandidates => (1u8, "DIRECT".to_owned()),
        EmptyFallbackPolicy::Target { name } => (2u8, name.clone()),
    };
    let fallback_kind = signal(init_fb_kind);
    let fallback_target = signal(init_fb_target);

    let current_pid_build = current_profile_id.clone();
    let build_rule: Rc<dyn Fn() -> Option<FilterGroupRule>> = Rc::new(move || {
        let base = preserved.get();
        let mut rule = base.clone();
        rule.name = name.get_untracked().trim().to_owned();
        rule.enabled = enabled.get_untracked();
        rule.group_type = group_type.get_untracked();

        if rule.group_type.uses_health_test() {
            let url = test_url.get_untracked();
            rule.test_url = (!url.trim().is_empty()).then(|| url.trim().to_owned());
            rule.test_interval = match parse_opt_u32(&test_interval.get_untracked(), "测速间隔")
            {
                Ok(v) => v,
                Err(e) => {
                    s.error(e);
                    return None;
                }
            };
            rule.tolerance = match parse_opt_u16(&tolerance.get_untracked(), "延迟容差") {
                Ok(v) => v,
                Err(e) => {
                    s.error(e);
                    return None;
                }
            };
        } else {
            rule.test_url = None;
            rule.test_interval = None;
            rule.tolerance = None;
        }

        rule.insert_position = match insert_pos_kind.get_untracked() {
            1 => GroupInsertPosition::Bottom,
            2 => {
                let target = after_group.get_untracked().trim().to_owned();
                if target.is_empty() {
                    s.error("请填写或选择插入位置的目标代理组".into());
                    return None;
                }
                GroupInsertPosition::After { group: target }
            }
            _ => GroupInsertPosition::Top,
        };
        rule.attach_to_all_selectors = attach_to_all_selectors.get_untracked();
        rule.attach_to_groups = attach_to_groups.get_untracked();
        rule.auto_route_services = auto_route_services.get_untracked();

        rule.require_not_google_cn = require_not_google_cn.get_untracked();
        rule.match_any_service = match_any_service.get_untracked();
        rule.services = selected_services.get_untracked();
        rule.accept_reachable = accept_reachable.get_untracked();
        rule.max_delay_ms = match parse_opt_u32(&max_delay_ms.get_untracked(), "最高延迟上限")
        {
            Ok(v) => v,
            Err(e) => {
                s.error(e);
                return None;
            }
        };
        rule.max_risk = match parse_opt_u8(&max_risk.get_untracked(), "IPPure 风险分上限") {
            Ok(v) => v,
            Err(e) => {
                s.error(e);
                return None;
            }
        };

        rule.scope = match scope_kind.get_untracked() {
            1 => {
                let names = scope_groups.get_untracked();
                if names.is_empty() {
                    s.error("请至少选择一个候选代理组".into());
                    return None;
                }
                CandidateScope::Groups { names }
            }
            2 => {
                let names = scope_providers.get_untracked();
                if names.is_empty() {
                    s.error("请至少选择一个候选节点集".into());
                    return None;
                }
                CandidateScope::Providers { names }
            }
            _ => CandidateScope::AllNodes,
        };
        rule.exclude_info_nodes = exclude_info_nodes.get_untracked();
        rule.include_regex = Some(include_regex.get_untracked());
        rule.exclude_regex = Some(exclude_regex.get_untracked());

        rule.interval_minutes = match parse_req_u32(&interval_minutes.get_untracked(), "筛选间隔")
        {
            Ok(v) => v,
            Err(e) => {
                s.error(e);
                return None;
            }
        };
        rule.run_on_start = run_on_start.get_untracked();

        if only_current_profile.get_untracked() {
            if !base.profile_ids.is_empty() {
                rule.profile_ids = base.profile_ids.clone();
            } else if !current_pid_build.is_empty() {
                rule.profile_ids = vec![current_pid_build.clone()];
            }
        } else {
            rule.profile_ids = Vec::new();
        }

        rule.probe_concurrency =
            match parse_req_u8(&probe_concurrency.get_untracked(), "探测并发数") {
                Ok(v) => v,
                Err(e) => {
                    advanced.set(true);
                    s.error(e);
                    return None;
                }
            };
        rule.cache_ttl_minutes =
            match parse_req_u32(&cache_ttl_minutes.get_untracked(), "缓存有效期") {
                Ok(v) => v,
                Err(e) => {
                    advanced.set(true);
                    s.error(e);
                    return None;
                }
            };
        rule.failed_recheck_minutes = match parse_req_u32(
            &failed_recheck_minutes.get_untracked(),
            "被过滤节点复查间隔",
        ) {
            Ok(v) => v,
            Err(e) => {
                advanced.set(true);
                s.error(e);
                return None;
            }
        };
        rule.max_candidates = match parse_req_u16(&max_candidates.get_untracked(), "最大候选数")
        {
            Ok(v) => v,
            Err(e) => {
                advanced.set(true);
                s.error(e);
                return None;
            }
        };
        rule.fail_threshold =
            match parse_req_u8(&fail_threshold.get_untracked(), "连续失败移出阈值") {
                Ok(v) => v,
                Err(e) => {
                    advanced.set(true);
                    s.error(e);
                    return None;
                }
            };

        rule.empty_fallback = match fallback_kind.get_untracked() {
            1 => EmptyFallbackPolicy::AllCandidates,
            2 => {
                let target = fallback_target.get_untracked().trim().to_owned();
                if target.is_empty() {
                    advanced.set(true);
                    s.error("请填写空集回退目标名称".into());
                    return None;
                }
                EmptyFallbackPolicy::Target { name: target }
            }
            _ => EmptyFallbackPolicy::KeepLast,
        };

        let normalized = rule.normalize();
        let mut to_validate = normalized.clone();
        if to_validate.id.is_empty() {
            to_validate.id = "draft".into();
        }
        if let Err(err) = to_validate.validate() {
            s.error(err.to_string());
            return None;
        }
        let dup_name = s
            .filter_groups
            .get_untracked()
            .rules
            .iter()
            .any(|r| r.id != normalized.id && r.name == normalized.name);
        if dup_name {
            s.error(format!("已存在同名的定时筛选代理组：{}", normalized.name));
            return None;
        }
        Some(normalized)
    });

    let build_save_run = build_rule.clone();
    let build_save = build_rule;
    let header_actions = row()
        .gap(px(8.))
        .child(
            button("保存并立即筛选", move || {
                if let Some(rule) = build_save_run() {
                    s.send(Action::filter_group(FilterGroupAction::SaveAndRun(rule)));
                }
            })
            .disabled(move || s.saving() || s.busy.get()),
        )
        .child(forms::submit(s, "保存筛选组", move || {
            if let Some(rule) = build_save() {
                s.send(Action::filter_group(FilterGroupAction::Save(rule)));
            }
        }));

    let group_section = section("代理组配置")
        .child(
            row()
                .gap(px(12.))
                .items_end()
                .child(field("代理组名称", "例如：AI 严选", name, false).flex_1())
                .child(view().pb(px(3.)).child(labeled_toggle(
                    "启用",
                    move || enabled.get(),
                    move || enabled.update(|v| *v = !*v),
                ))),
        )
        .child(
            view().gap(px(6.)).child(secondary("代理组类型")).child(
                row()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(FilterGroupType::ALL.map(|ty| {
                        chip(
                            format!("{} ({})", ty.label(), ty.as_clash_type()),
                            move || group_type.get() == ty,
                            move || group_type.set(ty),
                        )
                    })),
            ),
        )
        .child(when(
            move || group_type.get().uses_health_test(),
            move || {
                view()
                    .gap(px(10.))
                    .child(field("测速 URL", DEFAULT_TEST_URL, test_url, false))
                    .child(
                        row()
                            .gap(px(10.))
                            .child(field("测速间隔（秒）", "300", test_interval, false).flex_1())
                            .child(when(
                                move || {
                                    matches!(
                                        group_type.get(),
                                        FilterGroupType::UrlTest | FilterGroupType::Smart
                                    )
                                },
                                move || field("延迟容差（ms）", "50", tolerance, false).flex_1(),
                            )),
                    )
            },
        ))
        .child(
            view()
                .gap(px(6.))
                .child(secondary("插入位置"))
                .child(
                    row()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(chip(
                            "顶部",
                            move || insert_pos_kind.get() == 0,
                            move || insert_pos_kind.set(0),
                        ))
                        .child(chip(
                            "底部",
                            move || insert_pos_kind.get() == 1,
                            move || insert_pos_kind.set(1),
                        ))
                        .child(chip(
                            "指定组后",
                            move || insert_pos_kind.get() == 2,
                            move || insert_pos_kind.set(2),
                        )),
                )
                .child(when(
                    move || insert_pos_kind.get() == 2,
                    move || {
                        view()
                            .gap(px(6.))
                            .child(rule_edits::picker(
                                "选择目标代理组",
                                move || {
                                    let exclude = name.get();
                                    let (all_groups, _) = available_proxy_groups(s, &exclude);
                                    let mut items: Vec<SelectItem> = all_groups
                                        .into_iter()
                                        .map(|g| SelectItem::new(g.name.clone(), g.name))
                                        .collect();
                                    let cur = after_group.get();
                                    if !cur.is_empty()
                                        && !items.iter().any(|i| i.value.as_str() == cur)
                                    {
                                        items.insert(0, SelectItem::new(cur.clone(), cur));
                                    }
                                    items
                                },
                                move || after_group.get(),
                                move |v| after_group.set(v),
                            ))
                            .child(input_box(
                                "目标代理组",
                                "或手动输入代理组名",
                                after_group,
                                false,
                            ))
                    },
                )),
        )
        .child(view().h(px(1.)).bg(border()))
        .child(
            view()
                .gap(px(8.))
                .child(
                    secondary("流量接入")
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink()),
                )
                .child(setting(
                    "自动为所选服务添加前置分流规则（指向本组）",
                    "开启后自动在规则顶部添加所选内置/自定义服务的前置分流规则并指向本组；也可在下方将本组附加到现有代理组（如 🤖 AI / MESL），两种方式可单独或同时启用。",
                    toggle(
                        "自动为所选服务添加前置分流规则（指向本组）",
                        move || auto_route_services.get(),
                        move || auto_route_services.update(|v| *v = !*v),
                    ),
                ))
                .child(setting(
                    "自动附加到全部手动选择组",
                    "自动将本组加入订阅内所有手动选择（select）代理组；跳过自动测速/故障转移等自动组与其他筛选组，且不抢占 DIRECT / REJECT 默认首位。",
                    toggle(
                        "自动附加到全部手动选择组",
                        move || attach_to_all_selectors.get(),
                        move || attach_to_all_selectors.update(|v| *v = !*v),
                    ),
                ))
                .child(when(
                    move || attach_to_all_selectors.get(),
                    move || {
                        dynamic(move || {
                            let exclude = name.get();
                            let (_, selectors) = available_proxy_groups(s, &exclude);
                            let total = selectors.len();
                            let passthrough = selectors
                                .iter()
                                .filter(|g| g.leading_passthrough)
                                .count();
                            let note = if total == 0 {
                                "将在应用配置时自动接入当前订阅中的所有手动选择代理组（不抢占 DIRECT / REJECT 首位）。".to_owned()
                            } else if passthrough > 0 {
                                format!(
                                    "当前订阅共 {total} 个手动选择组将自动接入本筛选组（其中 {passthrough} 个默认直连/拦截组将插在 DIRECT / REJECT 之后）。"
                                )
                            } else {
                                format!("当前订阅共 {total} 个手动选择组将自动接入本筛选组。")
                            };
                            secondary(note).text_size(px(11.5))
                        })
                    },
                ))
                .child(when(
                    move || !attach_to_all_selectors.get(),
                    move || {
                        view()
                            .gap(px(6.))
                            .child(secondary(
                                "附加到指定代理组（可选，参考订阅代理组选择；不抢占 DIRECT / REJECT 默认首位）",
                            ))
                            .child(
                                row()
                                    .gap(px(8.))
                                    .items_center()
                                    .child(
                                        multi_select_picker(
                                            "选择附加代理组",
                                            move || {
                                                let exclude = name.get();
                                                let (_, selectors) =
                                                    available_proxy_groups(s, &exclude);
                                                if selectors.is_empty() {
                                                    return "当前订阅暂无可选手动代理组".into();
                                                }
                                                let remaining = attach_to_groups.with(|selected| {
                                                    selectors
                                                        .iter()
                                                        .filter(|g| {
                                                            !selected.iter().any(|v| v == &g.name)
                                                        })
                                                        .count()
                                                });
                                                if remaining == 0 {
                                                    format!(
                                                        "已选择全部 {} 个手动代理组",
                                                        selectors.len()
                                                    )
                                                } else {
                                                    format!(
                                                        "从当前订阅选择手动代理组（剩余 {remaining} 个）…"
                                                    )
                                                }
                                            },
                                            move || {
                                                let exclude = name.get();
                                                let (_, selectors) =
                                                    available_proxy_groups(s, &exclude);
                                                attach_to_groups.with(|selected| {
                                                    selectors
                                                        .into_iter()
                                                        .filter(|g| {
                                                            !selected.iter().any(|v| v == &g.name)
                                                        })
                                                        .map(|g| {
                                                            let title = if g.leading_passthrough {
                                                                format!(
                                                                    "{}  ·  默认直连/拦截",
                                                                    g.name
                                                                )
                                                            } else {
                                                                g.name.clone()
                                                            };
                                                            SelectItem::new(g.name, title)
                                                        })
                                                        .collect()
                                                })
                                            },
                                            move |picked| {
                                                push_unique_string(attach_to_groups, picked)
                                            },
                                        )
                                        .flex_1(),
                                    )
                                    .child(dynamic(move || {
                                        let exclude = name.get();
                                        let (_, selectors) = available_proxy_groups(s, &exclude);
                                        let non_direct: Vec<String> = selectors
                                            .into_iter()
                                            .filter(|g| !g.leading_passthrough)
                                            .map(|g| g.name)
                                            .collect();
                                        let has_unselected_non_direct =
                                            attach_to_groups.with(|selected| {
                                                non_direct.iter().any(|g| {
                                                    !selected.iter().any(|v| v == g)
                                                })
                                            });
                                        let has_selected =
                                            attach_to_groups.with(|list| !list.is_empty());
                                        let mut btns = row().gap(px(6.)).flex_shrink_0();
                                        if has_unselected_non_direct {
                                            let names = stored(non_direct);
                                            btns = btns.child(button("全选非直连", move || {
                                                let items = names.get();
                                                attach_to_groups.update(|list| {
                                                    for item in items {
                                                        if !list.iter().any(|v| v == &item) {
                                                            list.push(item);
                                                        }
                                                    }
                                                });
                                            }));
                                        }
                                        if has_selected {
                                            btns = btns.child(button("清空", move || {
                                                attach_to_groups.set(Vec::new());
                                            }));
                                        }
                                        btns
                                    })),
                            )
                            .child(selected_tags_row(attach_to_groups, "移除附加代理组"))
                            .child(
                                row()
                                    .gap(px(8.))
                                    .child(
                                        input_box(
                                            "附加目标代理组名",
                                            "或手动输入其他代理组名（如 🤖 AI / MESL / Proxy）",
                                            attach_input,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(button("添加", move || {
                                        add_string_item(attach_to_groups, attach_input);
                                    })),
                            )
                    },
                )),
        );

    let condition_section = section("筛选条件")
        .child(setting(
            "排除 Google 送中节点（非 CN）",
            "基于 Gemini / YouTube 实际出口地区判定，过滤已被送中的节点",
            toggle(
                "排除 Google 送中节点",
                move || require_not_google_cn.get(),
                move || require_not_google_cn.update(|v| *v = !*v),
            ),
        ))
        .child(
            row()
                .gap(px(8.))
                .items_center()
                .child(secondary("服务解锁条件").flex_1())
                .child(chip(
                    "全部满足 (AND)",
                    move || !match_any_service.get(),
                    move || match_any_service.set(false),
                ))
                .child(chip(
                    "满足任一 (OR)",
                    move || match_any_service.get(),
                    move || match_any_service.set(true),
                )),
        )
        .child(
            row()
                .flex_wrap()
                .gap(px(6.))
                .children(BUILTIN_SERVICE_ORDER.map(|target| {
                    chip(
                        target.name(),
                        move || {
                            selected_services
                                .with(|list| list.iter().any(|x| x.as_builtin() == Some(target)))
                        },
                        move || {
                            let sid = ServiceId::Builtin(target);
                            selected_services.update(|list| {
                                if let Some(pos) = list.iter().position(|x| x == &sid) {
                                    list.remove(pos);
                                } else {
                                    list.push(sid);
                                }
                            });
                        },
                    )
                })),
        )
        .child(
            view()
                .gap(px(6.))
                .child(
                    row()
                        .gap(px(8.))
                        .items_center()
                        .child(secondary("自定义服务").flex_1())
                        .child(
                            button("管理自定义服务", move || {
                                s.services_tab.set(2);
                                s.panel.set(Some(Panel::Services));
                            })
                            .min_h(px(28.))
                            .py(px(3.)),
                        ),
                )
                .child(dynamic(move || {
                    let custom = s.custom_services.get();
                    let mut items: Vec<(ServiceId, String)> = custom
                        .iter()
                        .filter(|c| c.enabled)
                        .map(|spec| (spec.service_id(), format!("{} · 自定义", spec.name)))
                        .collect();
                    selected_services.with(|selected| {
                        for sid in selected {
                            if let ServiceId::Custom(slug) = sid
                                && !items.iter().any(|(existing, _)| existing == sid)
                            {
                                let label_text = match custom.iter().find(|c| c.id == *slug) {
                                    Some(spec) => format!("{} · 已停用", spec.name),
                                    None => format!("{slug} · 已删除"),
                                };
                                items.push((sid.clone(), label_text));
                            }
                        }
                    });
                    if items.is_empty() {
                        return view().child(
                            secondary(
                                "暂无已启用的自定义服务，点击右侧「管理自定义服务」添加后即可在此勾选。",
                            )
                            .text_size(px(11.5)),
                        );
                    }
                    row()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(items.into_iter().map(|(sid, chip_label)| {
                            let sid_key = stored(sid);
                            chip(
                                chip_label,
                                move || {
                                    selected_services
                                        .with(|list| sid_key.with(|sid| list.contains(sid)))
                                },
                                move || {
                                    let sid = sid_key.get();
                                    selected_services.update(|list| {
                                        if let Some(pos) = list.iter().position(|x| x == &sid) {
                                            list.remove(pos);
                                        } else {
                                            list.push(sid);
                                        }
                                    });
                                },
                            )
                        }))
                })),
        )
        .child(setting(
            "接受「可达」状态",
            "开启后将 Reachable 也视为通过（默认严格要求 Available，Google / GitHub / Antigravity 除外）",
            toggle(
                "接受可达状态",
                move || accept_reachable.get(),
                move || accept_reachable.update(|v| *v = !*v),
            ),
        ))
        .child(
            row()
                .gap(px(10.))
                .child(
                    field("最高延迟上限（ms）", "留空不限制，例如 800", max_delay_ms, false)
                        .flex_1(),
                )
                .child(
                    field("IPPure 风险分上限（0–100）", "留空不限制，例如 39", max_risk, false)
                        .flex_1(),
                ),
        );

    let scope_section = section("候选节点范围")
        .child(
            row()
                .flex_wrap()
                .gap(px(6.))
                .child(chip(
                    "全部节点",
                    move || scope_kind.get() == 0,
                    move || scope_kind.set(0),
                ))
                .child(chip(
                    "指定代理组",
                    move || scope_kind.get() == 1,
                    move || scope_kind.set(1),
                ))
                .child(chip(
                    "指定节点集",
                    move || scope_kind.get() == 2,
                    move || scope_kind.set(2),
                )),
        )
        .child(when(
            move || scope_kind.get() == 1,
            move || {
                view()
                    .gap(px(6.))
                    .child(multi_select_picker(
                        "选择候选代理组",
                        move || {
                            let exclude = name.get();
                            let (all_groups, _) = available_proxy_groups(s, &exclude);
                            if all_groups.is_empty() {
                                return "当前订阅暂无可选代理组".into();
                            }
                            let remaining = scope_groups.with(|selected| {
                                all_groups
                                    .iter()
                                    .filter(|g| !selected.iter().any(|v| v == &g.name))
                                    .count()
                            });
                            if remaining == 0 {
                                format!("已选择全部 {} 个代理组", all_groups.len())
                            } else {
                                format!("从当前订阅选择候选代理组（剩余 {remaining} 个）…")
                            }
                        },
                        move || {
                            let exclude = name.get();
                            let (all_groups, _) = available_proxy_groups(s, &exclude);
                            scope_groups.with(|selected| {
                                all_groups
                                    .into_iter()
                                    .filter(|g| !selected.iter().any(|v| v == &g.name))
                                    .map(|g| SelectItem::new(g.name.clone(), g.name))
                                    .collect()
                            })
                        },
                        move |picked| push_unique_string(scope_groups, picked),
                    ))
                    .child(selected_tags_row(scope_groups, "移除候选代理组"))
                    .child(
                        row()
                            .gap(px(8.))
                            .child(
                                input_box(
                                    "候选代理组名",
                                    "或手动添加代理组名",
                                    scope_group_input,
                                    false,
                                )
                                .flex_1(),
                            )
                            .child(button("添加", move || {
                                add_string_item(scope_groups, scope_group_input);
                            })),
                    )
            },
        ))
        .child(when(
            move || scope_kind.get() == 2,
            move || {
                view()
                    .gap(px(6.))
                    .child(multi_select_picker(
                        "选择候选节点集",
                        move || {
                            let providers = available_proxy_providers(s);
                            if providers.is_empty() {
                                return "当前订阅暂无 proxy-providers".into();
                            }
                            let remaining = scope_providers.with(|selected| {
                                providers
                                    .iter()
                                    .filter(|p| !selected.iter().any(|v| v == *p))
                                    .count()
                            });
                            if remaining == 0 {
                                format!("已选择全部 {} 个节点集", providers.len())
                            } else {
                                format!("从当前订阅选择节点集（剩余 {remaining} 个）…")
                            }
                        },
                        move || {
                            let providers = available_proxy_providers(s);
                            scope_providers.with(|selected| {
                                providers
                                    .into_iter()
                                    .filter(|p| !selected.iter().any(|v| v == p))
                                    .map(|p| SelectItem::new(p.clone(), p))
                                    .collect()
                            })
                        },
                        move |picked| push_unique_string(scope_providers, picked),
                    ))
                    .child(selected_tags_row(scope_providers, "移除候选节点集"))
                    .child(
                        row()
                            .gap(px(8.))
                            .child(
                                input_box(
                                    "候选节点集名",
                                    "或输入 proxy-provider 名称",
                                    scope_provider_input,
                                    false,
                                )
                                .flex_1(),
                            )
                            .child(button("添加", move || {
                                add_string_item(scope_providers, scope_provider_input);
                            })),
                    )
            },
        ))
        .child(setting(
            "自动排除信息节点",
            "自动过滤「剩余流量 / 到期时间 / 官网 / 续费」等非代理提示节点",
            toggle(
                "自动排除信息节点",
                move || exclude_info_nodes.get(),
                move || exclude_info_nodes.update(|v| *v = !*v),
            ),
        ))
        .child(
            row()
                .gap(px(10.))
                .child(field("包含正则", "可选，例如 (?i)US|JP|SG", include_regex, false).flex_1())
                .child(field("排除正则", "可选，例如 (?i)HK|倍率", exclude_regex, false).flex_1()),
        );

    let schedule_section = section("定时与稳定性")
        .child(
            view()
                .gap(px(6.))
                .child(secondary("筛选周期"))
                .child(row().flex_wrap().gap(px(6.)).children(INTERVAL_PRESETS.map(
                    |(text, mins)| {
                        chip(
                            text,
                            move || {
                                interval_minutes
                                    .with(|v| v.trim().parse::<u32>().ok() == Some(mins))
                            },
                            move || interval_minutes.set(mins.to_string()),
                        )
                    },
                )))
                .child(
                    field(
                        "自定义间隔（分钟，0 为仅手动，支持 5–1440）",
                        "60",
                        interval_minutes,
                        false,
                    )
                    .w(px(260.)),
                ),
        )
        .child(setting(
            "启动时自动筛选",
            "内核启动或切换订阅后自动触发一次筛选",
            toggle(
                "启动时自动筛选",
                move || run_on_start.get(),
                move || run_on_start.update(|v| *v = !*v),
            ),
        ))
        .child(row().child(disclosure(
            "高级稳定性选项",
            move || advanced.get(),
            move || advanced.update(|v| *v = !*v),
        )))
        .child(when(
            move || advanced.get(),
            move || {
                view()
                    .gap(px(10.))
                    .pt(px(4.))
                    .child(
                        view().gap(px(6.)).child(secondary("生效作用域")).child(
                            row()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(chip(
                                    "全局（所有订阅）",
                                    move || !only_current_profile.get(),
                                    move || only_current_profile.set(false),
                                ))
                                .child(chip(
                                    profile_chip_title.clone(),
                                    move || only_current_profile.get(),
                                    move || only_current_profile.set(true),
                                )),
                        ),
                    )
                    .child(
                        row()
                            .gap(px(10.))
                            .child(
                                field("并发探测数（1–8）", "6", probe_concurrency, false).flex_1(),
                            )
                            .child(
                                field("探测缓存有效期（分钟）", "60", cache_ttl_minutes, false)
                                    .flex_1(),
                            ),
                    )
                    .child(
                        view()
                            .gap(px(6.))
                            .child(secondary("被过滤节点复查间隔"))
                            .child(row().flex_wrap().gap(px(6.)).children(
                                FAILED_RECHECK_PRESETS.map(|(text, mins)| {
                                    chip(
                                        text,
                                        move || {
                                            failed_recheck_minutes.with(|v| {
                                                v.trim().parse::<u32>().ok() == Some(mins)
                                            })
                                        },
                                        move || failed_recheck_minutes.set(mins.to_string()),
                                    )
                                }),
                            ))
                            .child(
                                field(
                                    "自定义复查间隔（分钟，0 同普通缓存，支持 0–10080）",
                                    "1440",
                                    failed_recheck_minutes,
                                    false,
                                )
                                .w(px(300.)),
                            )
                            .child(
                                secondary(
                                    "Google 送中或不支持/受限的节点默认 1 天后才重新探测，超时等临时故障仍按普通周期复查；点击「立即筛选」将忽略所有缓存全量重测。",
                                )
                                .text_size(px(11.5)),
                            ),
                    )
                    .child(
                        view()
                            .gap(px(6.))
                            .child(secondary("最大候选节点数"))
                            .child(row().flex_wrap().gap(px(6.)).children(
                                MAX_CANDIDATES_PRESETS.map(|(text, count)| {
                                    chip(
                                        text,
                                        move || {
                                            max_candidates.with(|v| {
                                                v.trim().parse::<u16>().ok() == Some(count)
                                            })
                                        },
                                        move || max_candidates.set(count.to_string()),
                                    )
                                }),
                            ))
                            .child(
                                row()
                                    .gap(px(10.))
                                    .child(
                                        field(
                                            "自定义最大候选数（0 为不限，支持 0–2000）",
                                            "0",
                                            max_candidates,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field("连续失败移出阈值（1–10）", "2", fail_threshold, false)
                                            .flex_1(),
                                    ),
                            ),
                    )
                    .child(
                        view()
                            .gap(px(6.))
                            .child(secondary("空集兜底策略（无节点满足条件时）"))
                            .child(
                                row()
                                    .flex_wrap()
                                    .gap(px(6.))
                                    .child(chip(
                                        "保留上次结果",
                                        move || fallback_kind.get() == 0,
                                        move || fallback_kind.set(0),
                                    ))
                                    .child(chip(
                                        "回退全部候选",
                                        move || fallback_kind.get() == 1,
                                        move || fallback_kind.set(1),
                                    ))
                                    .child(chip(
                                        "回退指定目标",
                                        move || fallback_kind.get() == 2,
                                        move || fallback_kind.set(2),
                                    )),
                            )
                            .child(when(
                                move || fallback_kind.get() == 2,
                                move || {
                                    field(
                                        "回退目标名称",
                                        "例如 DIRECT 或现有代理组名",
                                        fallback_target,
                                        false,
                                    )
                                },
                            )),
                    )
            },
        ));

    forms::content(
        s,
        title,
        header_actions,
        scrolled(
            stack()
                .child(group_section)
                .child(condition_section)
                .child(scope_section)
                .child(schedule_section),
        ),
    )
}

fn popover_menu(s: State, open: Signal<bool>) -> View {
    card()
        .w(px(328.))
        .p(px(10.))
        .gap(px(8.))
        .child(dynamic_view(move || {
            let snap = s.filter_groups.get();
            let any_running = snap.any_running();
            let enabled = snap.enabled;
            let mut body = view().gap(px(8.));

            let header_badge = if any_running {
                let (done, total) = running_totals(&snap);
                plugins::badge_view(format!("{done}/{total}"), BadgeTone::Warn)
            } else if !enabled {
                plugins::badge_view("已停用".into(), BadgeTone::Neutral)
            } else {
                plugins::badge_view(format!("{} 个", snap.rules.len()), BadgeTone::Neutral)
            };

            body = body.child(
                row()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        heading("定时筛选代理组")
                            .text_size(px(13.5))
                            .flex_1()
                            .truncate(),
                    )
                    .child(header_badge),
            );

            if snap.rules.is_empty() {
                body = body.child(
                    secondary(
                        "暂无定时筛选代理组。新建后可按周期自动筛选非送中且解锁指定服务的节点。",
                    )
                    .text_size(px(12.)),
                );
            } else {
                let mut rows = view().gap(px(4.));
                for rule in &snap.rules {
                    let st = snap.statuses.get(&rule.id);
                    let running = st.is_some_and(|v| v.progress.running);
                    let status_text = if let Some(st) = st {
                        if st.progress.running {
                            format!("筛选中 {}/{}", st.progress.completed, st.progress.total)
                        } else if !enabled || !rule.enabled {
                            "已停用".into()
                        } else if st.last_error.is_some() {
                            "筛选失败".into()
                        } else if st.used_fallback {
                            if st.matched_count == 0 {
                                "0 匹配 · 回退".into()
                            } else {
                                format!("0 匹配 · 保留上次 ({})", st.matched_count)
                            }
                        } else if st.last_run_at > 0 {
                            format!("{}/{} 匹配", st.matched_count, st.candidate_count)
                        } else {
                            "待筛选".into()
                        }
                    } else if !enabled || !rule.enabled {
                        "已停用".into()
                    } else {
                        "待筛选".into()
                    };
                    let status_color = if running {
                        accent()
                    } else if st.is_some_and(|v| v.last_error.is_some()) {
                        danger()
                    } else if st.is_some_and(|v| v.used_fallback) {
                        accent()
                    } else if enabled && rule.enabled && st.is_some_and(|v| v.last_run_at > 0) {
                        good()
                    } else {
                        muted()
                    };

                    let id_run = rule.id.clone();
                    let id_cancel = rule.id.clone();
                    let id_edit = rule.id.clone();
                    let rule_name = rule.name.clone();
                    let rule_name_edit = rule.name.clone();
                    let rule_enabled = rule.enabled;

                    let action_btn = if running {
                        icon_button(
                            format!("取消筛选 {rule_name}"),
                            CLOSE_ICON,
                            accent(),
                            move || {
                                s.send(Action::filter_group(FilterGroupAction::Cancel(Some(
                                    id_cancel.clone(),
                                ))));
                            },
                        )
                    } else {
                        icon_button(
                            format!("立即筛选 {rule_name}"),
                            REFRESH_ICON,
                            accent(),
                            move || {
                                s.send(Action::filter_group(FilterGroupAction::Run(
                                    id_run.clone(),
                                )));
                            },
                        )
                        .disabled(move || !s.running() || !enabled || !rule_enabled)
                    };

                    let mut col = view()
                        .flex_1()
                        .min_w(px(0.))
                        .gap(px(3.))
                        .child(
                            label(rule.name.clone())
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .truncate(),
                        )
                        .child(
                            secondary(status_text)
                                .text_size(px(11.))
                                .text_color(status_color)
                                .truncate(),
                        );
                    if let Some(tags) = reject_tags_row(st) {
                        col = col.child(tags);
                    }

                    rows = rows.child(
                        row()
                            .px(px(6.))
                            .py(px(5.))
                            .rounded(px(7.))
                            .gap(px(6.))
                            .items_center()
                            .hover(|h| h.bg(hover()))
                            .child(col)
                            .child(action_btn)
                            .child(icon_button(
                                format!("编辑筛选规则 {rule_name_edit}"),
                                EDIT_ICON,
                                muted(),
                                move || {
                                    open.set(false);
                                    s.panel
                                        .set(Some(Panel::FilterGroupEditor(Some(id_edit.clone()))));
                                },
                            )),
                    );
                }
                body = body.child(scroll().fade_edges().max_h(px(280.)).child(rows));
            }

            let mut footer = row().gap(px(6.)).flex_wrap();
            if !snap.rules.is_empty() {
                if any_running {
                    footer = footer.child(
                        button("取消全部", move || {
                            s.send(Action::filter_group(FilterGroupAction::Cancel(None)));
                        })
                        .min_h(px(30.))
                        .py(px(3.)),
                    );
                } else {
                    footer = footer.child(
                        button("全部筛选", move || {
                            s.send(Action::filter_group(FilterGroupAction::RunAll));
                        })
                        .min_h(px(30.))
                        .py(px(3.))
                        .disabled(move || !s.running() || !enabled),
                    );
                }
            }
            footer = footer
                .child(
                    primary_button("新建筛选组", move || {
                        open.set(false);
                        s.panel.set(Some(Panel::FilterGroupEditor(None)));
                    })
                    .min_h(px(30.))
                    .py(px(3.)),
                )
                .child(
                    button("管理全部", move || {
                        open.set(false);
                        s.plugins_tab.set(2);
                        s.goto(Page::Plugins);
                    })
                    .min_h(px(30.))
                    .py(px(3.)),
                );

            body.child(view().h(px(1.)).bg(border())).child(footer)
        }))
}

pub(super) fn toolbar(s: State) -> View {
    let open = signal(false);
    let trigger = view()
        .h(px(28.))
        .px(px(6.))
        .focusable(true)
        .label("定时筛选代理组")
        .role(AccessibilityRole::Button)
        .cursor_pointer()
        .rounded(px(7.))
        .flex_row()
        .items_center()
        .gap(px(4.))
        .transition_colors()
        .duration(transitions::RESPONSE)
        .ease_out()
        .focus_visible(|h| h.outline(px(2.)).outline_color(accent()))
        .hover(|h| h.bg(hover()))
        .child(dynamic_view(move || {
            let snap = s.filter_groups.get();
            if snap.any_running() {
                let (done, total) = running_totals(&snap);
                return row()
                    .gap(px(4.))
                    .items_center()
                    .child(spinner(false))
                    .child(secondary(format!("筛选中 {done}/{total}")).text_color(accent()));
            }
            let active = snap.enabled && snap.rules.iter().any(|r| r.enabled);
            let tone = if active { accent() } else { muted() };
            row()
                .gap(px(4.))
                .items_center()
                .child(icon(FILTER_ICON, 15., tone))
                .child(secondary("定时筛选").text_color(tone))
        }));

    view().child(
        nsh_base::popover()
            .open(move || Some(open.get()))
            .on_open_change(move |e: &nsh_base::PopoverEvent| {
                if let nsh_base::PopoverEvent::OpenChange(next, _) = e {
                    open.set(*next);
                }
            })
            .popup_class("transition duration-150 ease-out")
            .popup_starting_class("opacity-0 -translate-y-[4px]")
            .popup_ending_class("opacity-0 -translate-y-[2px] duration-100")
            .align(Align::End)
            .offset(px(4.))
            .margin(px(8.))
            .trigger(trigger)
            .child(popover_menu(s, open)),
    )
}

pub(super) fn group_header_extras(s: State, group_name: &str) -> Option<View> {
    let snap = s.filter_groups.get();
    let status = snap.status_by_group_name(group_name)?.clone();
    let running = status.progress.running;
    let enabled = status.enabled;
    let id_run = status.rule_id.clone();
    let id_cancel = status.rule_id.clone();
    let id_edit = status.rule_id.clone();
    let gname = status.name.clone();
    let gname_edit = status.name.clone();

    let pill = if running {
        row()
            .gap(px(4.))
            .px(px(7.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(tint())
            .items_center()
            .child(spinner(false))
            .child(
                secondary(format!(
                    "筛选中 {}/{}",
                    status.progress.completed, status.progress.total
                ))
                .text_size(px(11.))
                .text_color(accent()),
            )
    } else if status.last_error.is_some() {
        view()
            .px(px(7.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(danger_bg())
            .child(
                secondary("筛选失败")
                    .text_size(px(11.))
                    .text_color(danger()),
            )
    } else if status.used_fallback {
        let text = if status.matched_count == 0 {
            "0 匹配 · 回退".into()
        } else {
            format!("0 匹配 · 保留上次 ({})", status.matched_count)
        };
        view()
            .px(px(7.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(tint())
            .child(secondary(text).text_size(px(11.)).text_color(accent()))
    } else if status.last_run_at > 0 {
        view()
            .px(px(7.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(tint())
            .child(
                secondary(format!("定时筛选 · 命中 {}", status.matched_count))
                    .text_size(px(11.))
                    .text_color(accent()),
            )
    } else {
        view()
            .px(px(7.))
            .py(px(2.))
            .rounded(px(6.))
            .bg(inset())
            .child(secondary("定时筛选").text_size(px(11.)))
    };

    let has_breakdown = !running
        && (!status.reject_summary.is_empty()
            || has_candidate_truncation(&status)
            || status.last_error.is_some());
    let status_pill = if has_breakdown {
        let reason_open = signal(false);
        let trigger = pill
            .focusable(true)
            .role(AccessibilityRole::Button)
            .label(format!("查看 {} 淘汰原因", status.name))
            .cursor_pointer()
            .transition_colors()
            .duration(transitions::RESPONSE)
            .ease_out()
            .focus_visible(|h| h.outline(px(2.)).outline_color(accent()))
            .hover(|h| h.bg(hover()));
        let mut detail_card = card().w(px(292.)).p(px(10.)).gap(px(8.)).child(
            row()
                .gap(px(6.))
                .items_center()
                .child(
                    heading("筛选淘汰明细")
                        .text_size(px(13.))
                        .flex_1()
                        .truncate(),
                )
                .child(
                    secondary(format!(
                        "{}/{} 匹配",
                        status.matched_count, status.candidate_count
                    ))
                    .text_size(px(11.5))
                    .flex_shrink_0(),
                ),
        );
        if has_candidate_truncation(&status) {
            detail_card = detail_card.child(
                secondary(format!(
                    "受最大候选数限制，本次仅探测前 {}/{} 个节点；可在编辑 → 高级稳定性选项中设为 0（不限）。",
                    status.candidate_count, status.total_scope_count
                ))
                .text_size(px(11.5))
                .text_color(accent()),
            );
        }
        if let Some(tags) = reject_tags_row(Some(&status)) {
            detail_card = detail_card.child(tags);
        }
        if let Some(err) = &status.last_error {
            detail_card = detail_card.child(
                secondary(format!("最近错误：{err}"))
                    .text_size(px(11.5))
                    .text_color(danger()),
            );
        }
        view().child(
            nsh_base::popover()
                .open(move || Some(reason_open.get()))
                .on_open_change(move |e: &nsh_base::PopoverEvent| {
                    if let nsh_base::PopoverEvent::OpenChange(next, _) = e {
                        reason_open.set(*next);
                    }
                })
                .popup_class("transition duration-150 ease-out")
                .popup_starting_class("opacity-0 -translate-y-[4px]")
                .popup_ending_class("opacity-0 -translate-y-[2px] duration-100")
                .align(Align::End)
                .offset(px(4.))
                .margin(px(8.))
                .trigger(trigger)
                .child(detail_card),
        )
    } else {
        pill
    };

    let run_btn = if running {
        icon_button(
            format!("取消筛选 {gname}"),
            CLOSE_ICON,
            accent(),
            move || {
                s.send(Action::filter_group(FilterGroupAction::Cancel(Some(
                    id_cancel.clone(),
                ))));
            },
        )
    } else {
        icon_button(
            format!("立即筛选 {gname}"),
            REFRESH_ICON,
            accent(),
            move || {
                s.send(Action::filter_group(FilterGroupAction::Run(id_run.clone())));
            },
        )
        .disabled(move || !s.running() || !enabled)
    };

    let edit_btn = icon_button(
        format!("编辑筛选规则 {gname_edit}"),
        EDIT_ICON,
        muted(),
        move || {
            s.panel
                .set(Some(Panel::FilterGroupEditor(Some(id_edit.clone()))));
        },
    );

    Some(
        row()
            .gap(px(4.))
            .items_center()
            .flex_shrink_0()
            .child(status_pill)
            .child(run_btn)
            .child(edit_btn),
    )
}
