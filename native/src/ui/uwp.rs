//! Windows UWP / AppContainer loopback exemption modal (inspired by FlClash / EnableLoopback).
use super::*;
use crate::engine::uwp::{UwpAction, UwpSnapshot};
use std::{collections::BTreeSet, sync::Arc};

fn matches_query(app: &crate::engine::uwp::UwpApp, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    app.display_name.to_ascii_lowercase().contains(needle)
        || app.name.to_ascii_lowercase().contains(needle)
        || app.package_full_name.to_ascii_lowercase().contains(needle)
        || app.sid.to_ascii_lowercase().contains(needle)
}

pub(super) fn panel(s: State) -> View {
    let query = signal(String::new());
    let filter_mode = signal(0u8); // 0 = all, 1 = exempted, 2 = non-exempted
    let draft = signal(BTreeSet::<String>::new());
    let synced_ptr = stored(None::<usize>);

    effect(move || {
        if let Some(snap) = s.uwp_loopback.get() {
            let ptr = Arc::as_ptr(&snap) as usize;
            if synced_ptr.with(|last| *last != Some(ptr)) {
                synced_ptr.replace(Some(ptr));
                let initial: BTreeSet<String> = snap
                    .apps
                    .iter()
                    .filter(|a| a.exempted)
                    .map(|a| a.sid.clone())
                    .collect();
                draft.set(initial);
            }
        }
    });

    let dirty_count = move |snap: &UwpSnapshot, selected: &BTreeSet<String>| -> usize {
        snap.apps
            .iter()
            .filter(|a| selected.contains(&a.sid) != a.exempted)
            .count()
    };

    let actions = row()
        .gap(px(8.))
        .child(
            button("刷新", move || {
                s.uwp_loopback.set(None);
                s.send(Action::Uwp(UwpAction::Load));
            })
            .disabled(move || s.busy.get()),
        )
        .child(dynamic(move || {
            let (dirty, elevated) = s.uwp_loopback.with(|st| {
                let Some(snap) = st.as_ref() else {
                    return (0usize, true);
                };
                (
                    draft.with(|selected| dirty_count(snap, selected)),
                    snap.elevated,
                )
            });
            let title = if dirty == 0 {
                "应用豁免".to_owned()
            } else if elevated {
                format!("应用 {dirty} 项豁免")
            } else {
                format!("授权并应用 {dirty} 项")
            };
            primary_button(title, move || {
                let Some(snap) = s.uwp_loopback.get_untracked() else {
                    return;
                };
                let selected: Vec<String> = draft.get_untracked().into_iter().collect();
                s.send(Action::Uwp(UwpAction::Apply {
                    selected,
                    unknown: snap.unknown_exempt_sids.clone(),
                }));
            })
            .disabled(s.busy.get() || dirty == 0)
        }));

    let body = dynamic_view(move || {
        let Some(snap) = s.uwp_loopback.get() else {
            return view()
                .flex_1()
                .min_h(px(0.))
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(when(move || s.busy.get(), || spinner(false)))
                .child(secondary(move || {
                    if s.busy.get() {
                        "正在读取 Windows UWP 应用列表…"
                    } else {
                        "未能加载 UWP 应用列表，请点击重试。"
                    }
                }))
                .child(when(
                    move || !s.busy.get(),
                    move || {
                        button("重新读取", move || {
                            s.send(Action::Uwp(UwpAction::Load));
                        })
                    },
                ));
        };

        let needle = query.get().trim().to_ascii_lowercase();
        let mode = filter_mode.get();
        let selected = draft.get();
        let total = snap.apps.len();
        let selected_total = snap
            .apps
            .iter()
            .filter(|a| selected.contains(&a.sid))
            .count();
        let dirty = dirty_count(&snap, &selected);

        let visible: Vec<_> = snap
            .apps
            .iter()
            .filter(|a| matches_query(a, &needle))
            .filter(|a| match mode {
                1 => selected.contains(&a.sid),
                2 => !selected.contains(&a.sid),
                _ => true,
            })
            .cloned()
            .collect();

        let visible_sids_select: Vec<String> = visible.iter().map(|a| a.sid.clone()).collect();
        let visible_sids_clear = visible_sids_select.clone();

        let mut summary_row = row()
            .gap(px(8.))
            .flex_wrap()
            .items_center()
            .child(secondary(format!(
                "共 {total} 个 UWP 应用 · 已勾选 {selected_total} 个"
            )));
        if dirty > 0 {
            summary_row = summary_row.child(
                label(format!("· {dirty} 项待保存"))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(accent()),
            );
        }

        let mut top = view().gap(px(8.)).child(summary_row);
        if !snap.elevated {
            top = top.child(
                secondary(
                    "当前为普通权限，应用修改时将请求 Windows UAC 管理员授权，不会重启应用。",
                )
                .text_size(px(12.)),
            );
        }

        let visible_count = visible.len();
        let select_label = if visible_count < total {
            format!("勾选当前 {visible_count} 项")
        } else {
            "全选当前".to_owned()
        };
        let clear_label = if visible_count < total {
            format!("取消当前 {visible_count} 项")
        } else {
            "取消当前".to_owned()
        };
        let toolbar = row()
            .gap(px(8.))
            .flex_wrap()
            .items_center()
            .child(
                input_box("搜索 UWP 应用", "搜索应用名称、包名或 SID…", query, false)
                    .flex_1()
                    .min_w(px(180.)),
            )
            .children(
                [(0u8, "全部"), (1u8, "已豁免"), (2u8, "未豁免")].map(|(id, title)| {
                    chip(
                        title,
                        move || filter_mode.get() == id,
                        move || filter_mode.set(id),
                    )
                }),
            )
            .child(
                button(select_label, move || {
                    let sids = visible_sids_select.clone();
                    draft.update(|set| {
                        for sid in sids {
                            set.insert(sid);
                        }
                    });
                })
                .disabled(visible.is_empty()),
            )
            .child(
                button(clear_label, move || {
                    let sids = visible_sids_clear.clone();
                    draft.update(|set| {
                        for sid in &sids {
                            set.remove(sid);
                        }
                    });
                })
                .disabled(visible.is_empty()),
            );

        let list_view = if visible.is_empty() {
            view()
                .flex_1()
                .items_center()
                .justify_center()
                .py(px(28.))
                .child(secondary(if total == 0 {
                    "未检测到已安装的 UWP 应用。"
                } else {
                    "没有匹配的 UWP 应用。"
                }))
        } else {
            let mut rows = view().gap(px(4.));
            for app in visible {
                let sid = app.sid.clone();
                let is_on = selected.contains(&sid);
                let changed = is_on != app.exempted;
                let title = if app.display_name.is_empty() {
                    app.name.clone()
                } else {
                    app.display_name.clone()
                };
                let subtitle = if app.name.is_empty() || app.name == title {
                    app.sid.clone()
                } else {
                    format!("{}  ·  {}", app.name, app.sid)
                };
                let badge = if changed {
                    Some((if is_on { "待开启" } else { "待取消" }, accent()))
                } else if is_on {
                    Some(("已豁免", good()))
                } else {
                    None
                };

                let mut name_line = row().gap(px(6.)).items_center().child(
                    label(title.clone())
                        .font_weight(FontWeight::MEDIUM)
                        .truncate(),
                );
                if let Some((text_badge, color)) = badge {
                    name_line = name_line.child(
                        view()
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded(px(999.))
                            .bg(inset())
                            .child(
                                label(text_badge)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color),
                            ),
                    );
                }

                let sid_toggle = sid.clone();
                let switch_label = format!("UWP 回环豁免 {title}");
                rows = rows.child(
                    row()
                        .px(px(12.))
                        .py(px(9.))
                        .gap(px(12.))
                        .rounded(px(10.))
                        .bg(surface())
                        .items_center()
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.))
                                .gap(px(2.))
                                .child(name_line)
                                .child(
                                    secondary(subtitle)
                                        .text_size(px(11.5))
                                        .font_family("monospace")
                                        .truncate(),
                                ),
                        )
                        .child(
                            toggle(
                                "切换 UWP 回环豁免",
                                move || is_on,
                                move || {
                                    let key = sid_toggle.clone();
                                    draft.update(|set| {
                                        if !set.remove(&key) {
                                            set.insert(key);
                                        }
                                    });
                                },
                            )
                            .label(switch_label)
                            .disabled(move || s.busy.get()),
                        ),
                );
            }
            scrolled(rows).flex_1().min_h(px(0.))
        };

        view()
            .flex_1()
            .min_h(px(0.))
            .gap(px(10.))
            .child(top)
            .child(toolbar)
            .child(list_view)
    });

    forms::content(s, "UWP 应用回环豁免", actions, body)
}
