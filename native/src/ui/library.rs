mod preview;
use super::*;
use crate::{
    config::{OverrideScope, aggregate::is_aggregate},
    engine::plugins::{BUILTIN_DYNAMIC_FILTER, ManagedOverrideInfo, OverrideStage, PluginAction},
    storage,
};
pub(super) use preview::Preview;
use std::{
    cell::RefCell,
    collections::HashMap,
    io::Cursor,
    path::{Path, PathBuf},
};

thread_local! {
    static PROFILE_ICONS: RefCell<HashMap<PathBuf, Option<nsh_core::element::ImageSrc>>> =
        RefCell::new(HashMap::new());
}

fn decode_profile_icon(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = storage::read_limited(path, 2 * 1024 * 1024).ok()?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}

pub(super) fn pick(
    s: State,
    title: &'static str,
    folder: bool,
    done: impl FnOnce(PathBuf) + 'static,
) {
    spawn(async move {
        let dialog = file_dialog().title(title);
        let result = if folder {
            dialog.open_folder().await
        } else {
            dialog.open_file().await
        };
        match result {
            Ok(Some(path)) => done(path),
            Ok(None) => {}
            Err(e) => s.error(e),
        }
    });
}

pub(super) fn save_as(s: State, name: impl Into<String>, done: impl FnOnce(PathBuf) + 'static) {
    let name = name.into();
    spawn(async move {
        match file_dialog()
            .title("另存为新文件")
            .file_name(name)
            .save_file()
            .await
        {
            Ok(Some(p)) => done(p),
            Ok(None) => {}
            Err(e) => s.error(e),
        }
    });
}

fn export_filename(name: &str, suffix: &str) -> String {
    let mut safe = String::with_capacity(name.len());
    for ch in name.trim().chars() {
        if ch.is_control() || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            safe.push('-');
        } else {
            safe.push(ch);
        }
    }
    let trimmed = safe.trim_matches(|c: char| c.is_whitespace() || c == '.');
    let stem = if trimmed.is_empty() {
        "subscription"
    } else {
        trimmed
    };
    format!("{stem}{suffix}")
}

fn export_profile(
    s: State,
    id: String,
    name: String,
    format: crate::engine::profiles::ExportFormat,
) {
    let suffix = match format {
        crate::engine::profiles::ExportFormat::CompiledYaml => "-compiled.yaml",
        crate::engine::profiles::ExportFormat::SubscriptionYaml => ".yaml",
        crate::engine::profiles::ExportFormat::ShareLinks => "-links.txt",
    };
    let filename = export_filename(&name, suffix);
    save_as(s, filename, move |path| {
        s.send(Action::Profile(crate::engine::profiles::Request::Export {
            id,
            path,
            format,
        }))
    });
}

pub(super) fn backup(s: State) {
    spawn(async move {
        let filename = chrono::Local::now()
            .format("Clash-Club-%Y-%m-%d-%H%M%S.zip")
            .to_string();
        match file_dialog()
            .title("保存配置备份")
            .file_name(filename)
            .save_file()
            .await
        {
            Ok(Some(p)) => s.send(Action::Backup(p)),
            Ok(None) => {}
            Err(e) => s.error(e),
        }
    });
}

pub(super) fn import(s: State, path: PathBuf) {
    s.confirm("导入备份或旧版配置",format!("将导入选定的订阅、覆写和规则。仅导入已保存的 YAML 配置，旧版内置服务的订阅将保留为本地快照。替换前会自动备份。不会改动源文件。请确认信任其中的 JavaScript 脚本。\n\n{}",path.display()),Action::Import(path));
}

fn profile_meta_parts(item: &Value) -> Vec<String> {
    let mut parts = vec![];
    if !array(item, "override").is_empty() {
        parts.push(format!("{} 项覆写", array(item, "override").len()));
    }
    if let Some(note) = item["mergeSummary"].as_str().filter(|s| !s.is_empty()) {
        parts.push(note.to_owned());
    } else if let Some(note) = item["linkImport"].as_str().filter(|s| !s.is_empty()) {
        parts.push(note.to_owned());
    }
    let multi = array(item, "multiUserAgents");
    if !multi.is_empty() && item["mergeSummary"].as_str().unwrap_or_default().is_empty() {
        parts.push(format!("多 UA · {} 个", multi.len()));
    }
    let prio = array(item, "protocolPriority");
    if !prio.is_empty() {
        let text = prio
            .iter()
            .filter_map(Value::as_str)
            .take(3)
            .map(crate::config::subscription_merge::protocol_label)
            .collect::<Vec<_>>()
            .join(" > ");
        if !text.is_empty() {
            let suffix = if prio.len() > 3 { "…" } else { "" };
            parts.push(format!("协议优先：{text}{suffix}"));
        }
    }
    parts
}

fn metadata(item: &Value, kind: Kind) -> String {
    let mut parts = vec![];
    parts.push(if is_aggregate(item) {
        format!("聚合 · {} 个来源", array(item, "sources").len())
    } else if item["type"] == "remote" {
        "远程".to_owned()
    } else {
        "本地".to_owned()
    });
    if kind == Kind::Override {
        parts.push(
            if item["ext"] == "js" {
                "JavaScript"
            } else {
                "YAML"
            }
            .into(),
        )
    } else {
        parts.extend(profile_meta_parts(item));
    }
    if kind != Kind::Profile {
        let (updated, expire) = profile_date_parts(item);
        if let Some(u) = updated {
            parts.push(u);
        }
        if let Some((e, _)) = expire {
            parts.push(e);
        }
    }
    parts.join("  ·  ")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExpireTone {
    Normal,
    Soon,
    Expired,
}

fn profile_date_parts(item: &Value) -> (Option<String>, Option<(String, ExpireTone)>) {
    let updated = item["updated"]
        .as_i64()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M 更新")
                .to_string()
        });
    let expire = item["extra"]["expire"]
        .as_i64()
        .filter(|n| *n > 0)
        .and_then(|sec| chrono::DateTime::from_timestamp(sec, 0))
        .map(|t| {
            let now = chrono::Utc::now();
            let tone = if t <= now {
                ExpireTone::Expired
            } else if t - now <= chrono::Duration::days(7) {
                ExpireTone::Soon
            } else {
                ExpireTone::Normal
            };
            (
                t.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d 到期")
                    .to_string(),
                tone,
            )
        });
    (updated, expire)
}

pub(super) fn migrate(s: State) {
    if let Ok(path) = storage::legacy_dir()
        && path.join("profile.yaml").is_file()
    {
        import(s, path)
    } else {
        pick(s, "选择旧版数据目录", true, move |path| {
            import(s, path)
        })
    }
}

pub(super) fn restore(s: State) {
    pick(s, "选择 ZIP 备份", false, move |path| import(s, path))
}

pub(super) fn updatable(item: &Value) -> bool {
    item["type"] == "remote" && !item["pluginId"].is_string()
}

fn menu_section(title: &'static str, accent_tone: bool) -> View {
    view().px(px(9.)).py(px(4.)).child(
        secondary(title)
            .text_size(px(11.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if accent_tone { accent() } else { muted() }),
    )
}

fn menu_sep() -> impl IntoElement {
    nsh_base::menu_separator().my(px(4.)).h(px(1.)).bg(border())
}

fn menu_action(
    title: &'static str,
    icon_path: Option<&'static str>,
    trailing: Option<&'static str>,
    danger_tone: bool,
    on_select: impl Fn() + 'static,
) -> impl IntoElement {
    let mut item = nsh_base::menu_item()
        .accessibility_label(title)
        .on_select(on_select)
        .cursor_pointer()
        .h(px(32.))
        .rounded(px(7.))
        .px(px(9.))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .disabled_style(|v| v.opacity(0.45));
    let mut left = row().gap(px(8.)).min_w(px(0.));
    if let Some(path) = icon_path {
        left = left.child(icon(
            path,
            14.,
            if danger_tone { danger() } else { muted() },
        ));
    }
    if danger_tone {
        left = left.child(
            label(title)
                .text_color(danger())
                .font_weight(FontWeight::MEDIUM),
        );
        item = item
            .hover(|v| v.bg(danger_bg()))
            .focus_visible(|v| v.bg(danger_bg()))
            .child(left);
    } else {
        left = left.child(label(title));
        item = item
            .hover(|v| v.bg(hover()))
            .focus_visible(|v| v.bg(hover()))
            .child(left);
    }
    if let Some(ext) = trailing {
        item = item.child(secondary(ext).text_size(px(11.)).flex_shrink_0());
    }
    item
}

fn more_menu(
    s: State,
    kind: Kind,
    item: &Value,
    position: usize,
    c: &Catalog,
    managed: &str,
) -> impl IntoElement {
    let id = string(item, "id").to_owned();
    let name = string(item, "name").to_owned();
    let title = name.clone();
    let url = string(item, "url").trim().to_owned();
    let aggregate = kind == Kind::Profile && is_aggregate(item);
    let is_mesl = kind == Kind::Profile
        && item["type"] == "remote"
        && crate::engine::plugins::mesl::matches_url(&url);

    let trigger = view()
        .role(AccessibilityRole::Button)
        .label(format!("更多操作 {name}"))
        .focusable(true)
        .cursor_pointer()
        .size(px(30.))
        .rounded(px(8.))
        .items_center()
        .justify_center()
        .transition_colors()
        .duration(transitions::RESPONSE)
        .hover(|v| v.bg(hover()))
        .focus_visible(|v| v.outline(px(2.)).outline_color(accent()))
        .child(icon(MORE_ICON, 16., muted()));

    let mut popup = nsh_base::menu()
        .align(Align::End)
        .offset(px(4.))
        .margin(px(8.))
        .trigger(trigger)
        .popup_style(|v| {
            v.w(px(218.))
                .p(px(6.))
                .rounded(px(12.))
                .bg(surface())
                .border_1()
                .border_color(outline())
        });

    if kind == Kind::Profile {
        popup = popup.child(menu_section("配置管理", false));
        let key = id.clone();
        if aggregate {
            popup = popup.child(menu_action("编辑聚合", None, None, false, move || {
                s.panel.set(Some(Panel::Aggregate(Some(key.clone()))))
            }));
        } else {
            let doc = Document::Profile(key);
            popup = popup.child(menu_action("编辑", None, None, false, move || {
                s.send(Action::Read(doc.clone()))
            }));
        }
    }

    if updatable(item) {
        let key = id.clone();
        popup = popup.child(menu_action("订阅设置", None, None, false, move || {
            s.panel.set(Some(Panel::Source(kind, key.clone())))
        }));
    }

    {
        let key = id.clone();
        let title = title.clone();
        popup = popup.child(menu_action("重命名", None, None, false, move || {
            s.name.set(title.clone());
            s.panel.set(Some(Panel::Rename(kind, key.clone())));
        }));
    }

    if is_mesl {
        let key = id.clone();
        let pname = name.clone();
        popup = popup
            .child(menu_action(
                "MESL 登录更新",
                None,
                None,
                false,
                move || {
                    s.mesl_challenge.set(None);
                    s.panel.set(Some(Panel::MeslLogin {
                        profile_id: key.clone(),
                        profile_name: pname.clone(),
                    }));
                },
            ))
            .child(menu_action(
                "管理登录信息",
                None,
                None,
                false,
                move || {
                    s.plugins_tab.set(1);
                    s.goto(Page::Plugins);
                },
            ));
    }

    if kind == Kind::Override
        && c.item(Kind::Profile, managed)
            .is_ok_and(|p| p["ruleOverride"] != id)
        && crate::config::rule_edits::bindable(item)
    {
        let pid = managed.to_owned();
        let key = id.clone();
        popup = popup.child(menu_action(
            "绑定订阅规则",
            None,
            None,
            false,
            move || bind_rules(s, pid.clone(), key.clone()),
        ));
    }

    if kind == Kind::Profile {
        let sub_id = id.clone();
        let sub_name = name.clone();
        let comp_id = id.clone();
        let comp_name = name.clone();
        popup = popup
            .child(menu_sep())
            .child(menu_section("导出此订阅", true))
            .child(menu_action(
                "导出订阅 YAML",
                Some(EXPORT_ICON),
                Some(".yaml"),
                false,
                move || {
                    export_profile(
                        s,
                        sub_id.clone(),
                        sub_name.clone(),
                        crate::engine::profiles::ExportFormat::SubscriptionYaml,
                    )
                },
            ))
            .child(menu_action(
                "导出编译后的 YAML",
                Some(EXPORT_ICON),
                Some(".yaml"),
                false,
                move || {
                    export_profile(
                        s,
                        comp_id.clone(),
                        comp_name.clone(),
                        crate::engine::profiles::ExportFormat::CompiledYaml,
                    )
                },
            ));
        if item["type"] == "remote" && !url.is_empty() {
            let copy_url = url.clone();
            popup = popup.child(menu_action(
                "复制订阅地址",
                Some(COPY_ICON),
                None,
                false,
                move || {
                    let text = copy_url.clone();
                    spawn(async move {
                        match set_clipboard_text(text).await {
                            nsh_core::element::ClipboardWrite::Failed => {
                                s.error("无法写入剪贴板，请稍后重试。".into())
                            }
                            _ => s.notify("已复制订阅地址"),
                        }
                    });
                },
            ));
        }
    }

    let len = c.items(kind).len();
    if len > 1 {
        popup = popup.child(menu_sep());
        for (delta, title_label, at_end) in [
            (-1, "上移", position == 0),
            (1, "下移", position + 1 == len),
        ] {
            let key = id.clone();
            popup = popup.child(
                nsh_base::menu_item()
                    .accessibility_label(title_label)
                    .disabled(move || {
                        at_end || s.busy.get() || !s.filter.with(|q| q.trim().is_empty())
                    })
                    .on_select(move || s.change(Change::Move(kind, key.clone(), delta)))
                    .cursor_pointer()
                    .h(px(32.))
                    .rounded(px(7.))
                    .px(px(9.))
                    .flex_row()
                    .items_center()
                    .hover(|v| v.bg(hover()))
                    .focus_visible(|v| v.bg(hover()))
                    .disabled_style(|v| v.opacity(0.45))
                    .child(label(title_label)),
            );
        }
    }

    let active = kind == Kind::Profile && id == c.current();
    let replacement = c
        .items(kind)
        .iter()
        .find(|v| v["id"] != id)
        .map(|v| string(v, "name").to_owned());
    popup.child(menu_sep()).child(
        nsh_base::menu_item()
            .accessibility_label("删除")
            .disabled(move || s.busy.get())
            .on_select(move || {
                let action = Action::Change(Change::Remove(kind, id.clone()));
                if active && s.running() {
                    if let Some(next) = &replacement {
                        s.confirm(
                            format!("删除「{name}」"),
                            format!(
                                "内核正在使用这份订阅。删除后会立即改用「{next}」，现有连接可能中断。"
                            ),
                            action,
                        );
                    } else {
                        s.confirm(
                            format!("删除「{name}」"),
                            "这是最后一份订阅。删除后会停止内核并释放代理，现有连接会中断。",
                            action,
                        );
                    }
                } else {
                    s.send(action)
                }
            })
            .cursor_pointer()
            .h(px(32.))
            .rounded(px(7.))
            .px(px(9.))
            .flex_row()
            .items_center()
            .hover(|v| v.bg(danger_bg()))
            .focus_visible(|v| v.bg(danger_bg()))
            .disabled_style(|v| v.opacity(0.45))
            .child(label("删除").text_color(danger()).font_weight(FontWeight::MEDIUM)),
    )
}

fn compact_button(title: impl Into<String>, click: impl Fn() + 'static) -> View {
    let title = title.into();
    control(title.clone(), click)
        .px(px(10.))
        .min_h(px(28.))
        .py(px(3.))
        .bg(surface())
        .border_1()
        .border_color(outline())
        .hover(|s| s.bg(hover()))
        .flex_shrink_0()
        .justify_center()
        .items_center()
        .child(
            label(title)
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM),
        )
}

fn bind_rules(s: State, profile: String, id: String) {
    if let Some(revision) = s
        .status
        .with_untracked(|status| status.as_ref().map(|st| st.revision))
    {
        s.change(Change::RuleOverrides {
            revision,
            profile,
            global: None,
            local: None,
            binding: Some(id),
            override_text: None,
        });
    }
}

fn entry(s: State, c: &Catalog, kind: Kind, position: usize, managed: &str) -> View {
    if kind == Kind::Profile {
        profile_entry(s, c, position, managed)
    } else {
        override_entry(s, c, position, managed)
    }
}

fn profile_entry(s: State, c: &Catalog, position: usize, managed: &str) -> View {
    let item = &c.items(Kind::Profile)[position];
    let id = string(item, "id").to_owned();
    let name = string(item, "name").to_owned();
    let active = c.current() == id;
    let aggregate = is_aggregate(item);
    let url = string(item, "url").to_owned();
    let key = id.clone();
    let switching = computed(move || {
        s.feedback.find(|i| match i {
            feedback::Intent::Profile(v) => Some(*v == key),
            _ => None,
        })
    });
    let selected = move || switching.get().unwrap_or(active);

    let mut header_actions = row().gap(px(4.)).flex_shrink_0();
    if !active {
        let key = id.clone();
        header_actions = header_actions.child(
            compact_button("使用", move || {
                s.change(Change::SelectProfile(key.clone()))
            })
            .disabled(move || switching.get().is_some())
            .accessibility_description(format!("切换到「{name}」")),
        );
    }
    if item["type"] == "local" && !item["pluginId"].is_string() {
        let key = id.clone();
        header_actions = header_actions.child(compact_button("节点与规则", move || {
            s.send(Action::BrowseLocal(
                key.clone(),
                crate::config::local::Section::Nodes,
            ))
        }));
    }
    if updatable(item) {
        let key = id.clone();
        let status = id.clone();
        header_actions = header_actions.child(dynamic(move || {
            let waiting = s.feedback.updating(Kind::Profile, &status);
            let key = key.clone();
            control(if waiting { "更新中…" } else { "更新" }, move || {
                s.send(Action::RefreshItem(Kind::Profile, key.clone()))
            })
            .size(px(30.))
            .rounded(px(8.))
            .items_center()
            .justify_center()
            .hover(|h| h.bg(hover()))
            .disabled(waiting)
            .child(if waiting {
                spinner(false)
            } else {
                view().child(icon(REFRESH_ICON, 15., muted()))
            })
        }));
    }
    header_actions = header_actions.child(more_menu(s, Kind::Profile, item, position, c, managed));

    let type_text = if aggregate {
        format!("聚合 · {} 个来源", array(item, "sources").len())
    } else if item["type"] == "remote" {
        "远程".to_owned()
    } else {
        "本地".to_owned()
    };
    let extra_meta = profile_meta_parts(item).join(" · ");
    let legacy_plugin = item["type"] == "remote" && item["pluginId"].is_string();
    let is_mesl = item["type"] == "remote"
        && !item["pluginId"].is_string()
        && crate::engine::plugins::mesl::matches_url(&url);

    let mut meta_row = row()
        .gap(px(5.))
        .min_w(px(0.))
        .child(secondary(type_text).text_size(px(12.)).flex_shrink_0());
    if !extra_meta.is_empty() {
        meta_row = meta_row
            .child(secondary("·").text_size(px(12.)).flex_shrink_0())
            .child(
                secondary(extra_meta)
                    .text_size(px(12.))
                    .min_w(px(0.))
                    .truncate(),
            );
    }
    if legacy_plugin {
        meta_row = meta_row
            .child(secondary("·").text_size(px(12.)).flex_shrink_0())
            .child(
                secondary("请在旧版更新此订阅")
                    .text_size(px(12.))
                    .truncate(),
            );
    }
    if is_mesl {
        let key = id.clone();
        let pname = name.clone();
        meta_row = meta_row.child(dynamic(move || {
            let snap = s.plugins.get();
            if !snap.mesl_enabled {
                return view();
            }
            let logged_in = snap.mesl_logged_in;
            let text_label = if logged_in {
                if snap.mesl_email.is_empty() {
                    "已登录".to_owned()
                } else {
                    snap.mesl_email.clone()
                }
            } else {
                "MESL 登录更新".to_owned()
            };
            let a11y = if logged_in {
                format!("已登录 {}", text_label)
            } else {
                "登录更新".to_owned()
            };
            let key = key.clone();
            let pname = pname.clone();
            row()
                .gap(px(5.))
                .min_w(px(0.))
                .child(secondary("·").text_size(px(12.)).flex_shrink_0())
                .child(
                    control(a11y, move || {
                        s.mesl_challenge.set(None);
                        s.panel.set(Some(Panel::MeslLogin {
                            profile_id: key.clone(),
                            profile_name: pname.clone(),
                        }));
                    })
                    .flex_row()
                    .items_center()
                    .gap(px(5.))
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(5.))
                    .min_w(px(0.))
                    .hover(|h| h.bg(tint()))
                    .disabled(move || s.busy.get())
                    .children(logged_in.then(|| dot(good()).size(px(6.))))
                    .child(
                        secondary(text_label)
                            .text_size(px(12.))
                            .text_color(accent())
                            .min_w(px(0.))
                            .truncate(),
                    ),
                )
        }));
    }

    let title = row()
        .min_w(px(0.))
        .gap(px(7.))
        .child(heading(name.clone()).truncate().min_w(px(0.)))
        .child(when(selected, move || {
            row()
                .transition_colors()
                .duration(transitions::RESPONSE)
                .gap(px(5.))
                .rounded(px(6.))
                .px(px(7.))
                .py(px(2.))
                .flex_shrink_0()
                .bg(move || {
                    if switching.get() == Some(true) {
                        tint()
                    } else {
                        ok_bg()
                    }
                })
                .child(
                    dot(move || {
                        if switching.get() == Some(true) {
                            accent()
                        } else {
                            good()
                        }
                    })
                    .size(px(6.)),
                )
                .child(
                    secondary(move || {
                        if switching.get() == Some(true) {
                            "切换中…"
                        } else {
                            "使用中"
                        }
                    })
                    .text_color(move || {
                        if switching.get() == Some(true) {
                            accent()
                        } else {
                            good()
                        }
                    })
                    .text_size(px(11.)),
                )
        }));

    let glyph = if aggregate {
        "M4 5h7v5H4zM13 14h7v5h-7zM7 10v6h6M16 14V7h-5"
    } else if item["type"] == "remote" {
        "M6 18a4.5 4.5 0 0 1-.6-9A6.5 6.5 0 0 1 18 8a5 5 0 1 1 .8 10H6Z"
    } else {
        Page::Profiles.path()
    };
    let icon_id = id.clone();
    let fallback_emblem = move || {
        view()
            .size(px(36.))
            .rounded(px(10.))
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .bg(if active { tint() } else { inset() })
            .child(icon(glyph, 18., if active { accent() } else { muted() }))
    };
    let avatar = dynamic_view(move || {
        let path = s.plugins.get().profile_icons.get(&icon_id).cloned();
        let Some(path) = path else {
            return fallback_emblem();
        };
        let cached = PROFILE_ICONS.with(|cache| cache.borrow().get(&path).cloned());
        let src = state::live(cached.clone().flatten());
        if cached.is_none() {
            let load_path = path.clone();
            let job = spawn(async move {
                let decoded = blocking(move || {
                    let pixels = decode_profile_icon(&load_path);
                    (load_path, pixels)
                })
                .await;
                if let Ok((path, pixels)) = decoded {
                    let icon =
                        pixels.map(|(w, h, raw)| nsh_core::element::ImageSrc::rgba(w, h, raw));
                    PROFILE_ICONS.with(|cache| {
                        let mut cache = cache.borrow_mut();
                        if cache.len() >= 128 {
                            cache.clear();
                        }
                        cache.insert(path, icon.clone());
                    });
                    src.set(icon);
                }
            });
            cleanup(move || job.cancel());
        }
        dynamic_view(move || {
            if let Some(icon) = src.get() {
                return view()
                    .size(px(36.))
                    .rounded(px(10.))
                    .bg(if active { tint() } else { inset() })
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .flex_shrink_0()
                    .child(image(icon).size(px(24.)).rounded(px(6.)));
            }
            fallback_emblem()
        })
    });

    let (used, total, usage) = sidebar::usage(item, false);
    let quota = (total > 0).then(|| {
        let high_usage = used.saturating_mul(5) >= total.saturating_mul(4);
        let fill_color = if used >= total {
            danger()
        } else if high_usage {
            selected_edge()
        } else {
            good()
        };
        let rem_color = if used >= total {
            danger()
        } else if high_usage {
            accent()
        } else {
            ink()
        };
        view()
            .gap(px(5.))
            .child(
                row()
                    .gap(px(8.))
                    .child(secondary(format!("已用 {usage}")).flex_1().truncate())
                    .child(
                        label(format!("剩余 {}", bytes(total.saturating_sub(used))))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rem_color)
                            .flex_shrink_0(),
                    ),
            )
            .child(
                view()
                    .w_full()
                    .h(px(5.))
                    .rounded(px(3.))
                    .bg(inset())
                    .overflow_hidden()
                    .child(
                        view()
                            .w(relative(used.min(total) as f32 / total as f32))
                            .h_full()
                            .rounded(px(3.))
                            .bg(fill_color),
                    ),
            )
    });

    let (updated, expire) = profile_date_parts(item);
    let footer = (updated.is_some() || expire.is_some()).then(|| {
        let mut line = row()
            .gap(px(8.))
            .pt(px(8.))
            .border_t_1()
            .border_color(border())
            .test_id("subscription-dates");
        if let Some(u) = updated {
            line = line.child(
                secondary(u)
                    .text_size(px(11.5))
                    .flex_1()
                    .min_w(px(0.))
                    .truncate(),
            );
        } else {
            line = line.child(spacer());
        }
        if let Some((e, tone)) = expire {
            line = line.child(secondary(e).text_size(px(11.5)).flex_shrink_0().text_color(
                match tone {
                    ExpireTone::Expired => danger(),
                    ExpireTone::Soon => accent(),
                    ExpireTone::Normal => muted(),
                },
            ));
        }
        line
    });

    let target = id.clone();
    let highlight = id.clone();
    card()
        .key(id)
        .relative()
        .role(AccessibilityRole::Button)
        .label(format!("预览订阅 {name}"))
        .focusable(true)
        .cursor_pointer()
        .transition_colors()
        .duration(transitions::RESPONSE)
        .p(px(14.))
        .gap(px(10.))
        .focus_visible(|v| v.outline(px(2.)).outline_color(accent()))
        .hover(|v| v.bg(hover()))
        .on_press(move || s.preview.id.set(target.clone()))
        .border_color(move || {
            if s.preview.id.with(|v| v == &highlight) {
                selected_edge()
            } else {
                border()
            }
        })
        .child(when(selected, move || {
            view()
                .absolute()
                .left(px(0.))
                .top(px(11.))
                .bottom(px(11.))
                .w(px(3.))
                .rounded(px(2.))
                .bg(move || {
                    if switching.get() == Some(true) {
                        accent()
                    } else {
                        good()
                    }
                })
        }))
        .child(
            row()
                .gap(px(10.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(avatar)
                        .child(
                            view()
                                .min_w(px(0.))
                                .flex_1()
                                .gap(px(3.))
                                .child(title)
                                .child(meta_row),
                        ),
                )
                .child(header_actions),
        )
        .children(quota)
        .children(footer)
}

fn override_entry(s: State, c: &Catalog, position: usize, managed: &str) -> View {
    let item = &c.items(Kind::Override)[position];
    let id = string(item, "id").to_owned();
    let name = string(item, "name").to_owned();
    let mut actions = row().gap(px(7.)).flex_wrap();
    if item["type"] == "remote" {
        if !item["pluginId"].is_string() {
            let key = id.clone();
            let status = id.clone();
            actions = actions.child(dynamic(move || {
                let waiting = s.feedback.updating(Kind::Override, &status);
                let key = key.clone();
                button(if waiting { "更新中…" } else { "更新" }, move || {
                    s.send(Action::RefreshItem(Kind::Override, key.clone()))
                })
                .disabled(waiting)
            }));
        } else {
            actions = actions.child(secondary("请在旧版更新此订阅"));
        }
    }
    let mut bound_editor = None;
    {
        let profile = c.item(Kind::Profile, managed).ok();
        let global = item["global"] == true;
        let has_profile = profile.is_some();
        let attached = profile.is_some_and(|p| array(p, "override").iter().any(|v| v == &id));
        let key = id.clone();
        actions = actions
            .child(
                labeled_toggle(
                    "全局",
                    move || global,
                    move || {
                        s.change(Change::OverrideScope {
                            id: key.clone(),
                            profile: String::new(),
                            scope: if global {
                                OverrideScope::None
                            } else {
                                OverrideScope::Global
                            },
                        });
                    },
                )
                .disabled(move || s.busy.get()),
            )
            .child({
                let key = id.clone();
                let pid = managed.to_owned();
                button(
                    if global || attached {
                        "已应用"
                    } else {
                        "应用"
                    },
                    move || {
                        s.change(Change::OverrideScope {
                            id: key.clone(),
                            profile: pid.clone(),
                            scope: if attached {
                                OverrideScope::None
                            } else {
                                OverrideScope::Subscription
                            },
                        });
                    },
                )
                .opacity(if attached && !global { 0.50 } else { 1.0 })
                .disabled(move || global || !has_profile || s.busy.get())
            });
        if let Some(profile) = profile.filter(|p| p["ruleOverride"] == id).or_else(|| {
            c.items(Kind::Profile)
                .iter()
                .find(|p| p["ruleOverride"] == id)
        }) {
            bound_editor = Some(string(profile, "id").to_owned());
        }
        actions = actions.child(spacer());
    }
    {
        let key = id.clone();
        actions = actions.child(if let Some(profile) = bound_editor {
            button("编辑规则", move || {
                s.send(Action::RuleOverrides {
                    profile: profile.clone(),
                    global: false,
                })
            })
        } else {
            let doc = Document::Override(key);
            button("编辑", move || s.send(Action::Read(doc.clone())))
        });
    }
    let details = metadata(item, Kind::Override);
    let more = more_menu(s, Kind::Override, item, position, c, managed);
    card()
        .key(id)
        .transition_colors()
        .duration(transitions::RESPONSE)
        .p(px(14.))
        .gap(px(12.))
        .child(
            row()
                .gap(px(12.))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.))
                        .flex_row()
                        .items_center()
                        .gap(px(10.))
                        .child(emblem(Page::Overrides.path(), false))
                        .child(
                            view()
                                .min_w(px(0.))
                                .flex_1()
                                .gap(px(4.))
                                .child(heading(name).truncate().min_w(px(0.)))
                                .children((!details.is_empty()).then(|| secondary(details))),
                        ),
                )
                .child(more),
        )
        .child(actions)
}

fn override_pill(text: &'static str, fg: AdaptiveColor, bg: AdaptiveColor) -> View {
    view()
        .flex_shrink_0()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(999.))
        .bg(bg)
        .child(
            label(text)
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg),
        )
}

fn managed_override_entry(
    s: State,
    item: &ManagedOverrideInfo,
    managed: &str,
    has_profile: bool,
) -> View {
    let id = item.id.clone();
    let name = item.name.clone();
    let enabled = item.enabled;
    let is_dynamic_filter = id == BUILTIN_DYNAMIC_FILTER;
    let stage_label = match item.stage {
        OverrideStage::Pre => "前置",
        OverrideStage::Post => "后置",
    };

    let mut title_row = row()
        .gap(px(6.))
        .flex_wrap()
        .child(heading(name.clone()).truncate().min_w(px(0.)))
        .child(override_pill("插件托管", accent(), tint()))
        .child(if item.builtin {
            override_pill("内置", muted(), inset())
        } else {
            override_pill("自定义 JS", good(), ok_bg())
        })
        .child(override_pill(stage_label, muted(), inset()));
    if !enabled {
        title_row = title_row.child(override_pill("已停用", muted(), inset()));
    }

    let mut info = view().min_w(px(0.)).flex_1().gap(px(4.)).child(title_row);
    if !item.description.is_empty() {
        info = info.child(secondary(item.description.clone()).truncate());
    }
    if !item.summary.is_empty() {
        info = info.child(
            secondary(item.summary.clone())
                .text_size(px(11.5))
                .truncate(),
        );
    }

    let mut actions = row().gap(px(7.)).flex_wrap();
    if is_dynamic_filter {
        let toggle_name = name.clone();
        actions = actions
            .child(
                toggle(
                    "切换动态筛选",
                    move || enabled,
                    move || s.send(Action::Plugin(PluginAction::ToggleDynamicFilter(!enabled))),
                )
                .label(format!("切换 {toggle_name}"))
                .disabled(move || s.busy.get()),
            )
            .child(spacer())
            .child({
                let preview_id = id.clone();
                button("查看生成", move || {
                    s.send(Action::Plugin(PluginAction::PreviewManagedOverride(
                        preview_id.clone(),
                    )))
                })
                .disabled(move || s.busy.get())
            })
            .child(button("管理筛选组", move || {
                s.plugins_tab.set(2);
                s.goto(Page::Plugins);
            }));
    } else {
        let global = item.global;
        let attached = has_profile && item.profile_ids.iter().any(|p| p == managed);
        let id_global = id.clone();
        let id_scope = id.clone();
        let id_toggle = id.clone();
        let preview_id = id.clone();
        let pid = managed.to_owned();
        let toggle_name = name.clone();
        actions = actions
            .child(
                labeled_toggle(
                    "全局",
                    move || global,
                    move || {
                        s.send(Action::Plugin(PluginAction::SetOverridePluginScope {
                            id: id_global.clone(),
                            profile: String::new(),
                            scope: if global {
                                OverrideScope::None
                            } else {
                                OverrideScope::Global
                            },
                        }));
                    },
                )
                .disabled(move || s.busy.get()),
            )
            .child(
                button(
                    if global || attached {
                        "已应用"
                    } else {
                        "应用"
                    },
                    move || {
                        s.send(Action::Plugin(PluginAction::SetOverridePluginScope {
                            id: id_scope.clone(),
                            profile: pid.clone(),
                            scope: if attached {
                                OverrideScope::None
                            } else {
                                OverrideScope::Subscription
                            },
                        }));
                    },
                )
                .opacity(if attached && !global { 0.50 } else { 1.0 })
                .disabled(move || global || !has_profile || s.busy.get()),
            )
            .child(
                toggle(
                    "切换覆写插件",
                    move || enabled,
                    move || {
                        s.send(Action::Plugin(PluginAction::ToggleOverridePlugin(
                            id_toggle.clone(),
                            !enabled,
                        )))
                    },
                )
                .label(format!("切换 {toggle_name}"))
                .disabled(move || s.busy.get()),
            )
            .child(spacer())
            .child(
                button("查看生成", move || {
                    s.send(Action::Plugin(PluginAction::PreviewManagedOverride(
                        preview_id.clone(),
                    )))
                })
                .disabled(move || s.busy.get()),
            )
            .child(button("管理插件", move || {
                s.plugins_tab.set(2);
                s.goto(Page::Plugins);
            }));
    }

    card()
        .key(format!("managed:{id}"))
        .transition_colors()
        .duration(transitions::RESPONSE)
        .p(px(14.))
        .gap(px(12.))
        .child(
            row()
                .gap(px(10.))
                .child(emblem(Page::Plugins.path(), enabled))
                .child(info),
        )
        .child(actions)
}

fn add_subscription(s: State, address: &str) {
    let url = address.trim();
    if crate::config::subscription::parse_url(url).is_err() {
        s.error("请输入 HTTP 或 HTTPS 地址".into());
        return;
    }
    s.send(Action::Fetch(
        Kind::Profile,
        json!({
            "name": "",
            "url": url,
            "useProxy": false,
            "interval": 0,
            "autoUpdate": false,
            "allowFixedInterval": true
        }),
    ));
}

fn paste_subscription(s: State) {
    spawn(async move {
        let address = clipboard_text().await;
        if address.trim().is_empty() {
            s.error("剪贴板中没有订阅地址".into());
            return;
        }
        add_subscription(s, &address);
    });
}

pub(super) fn library(s: State, kind: Kind) -> View {
    let profiles = kind == Kind::Profile;
    let backups = signal(false);
    let selection = signal(String::new());
    let managed = computed(move || {
        let Some(c) = s.config() else {
            return String::new();
        };
        let id = selection.get();
        if c.item(Kind::Profile, &id).is_ok() {
            id
        } else {
            c.current().to_owned()
        }
    });
    let downloading = move || {
        s.busy.get()
            || s.feedback.has(|intent| {
                matches!(
                    intent,
                    feedback::Intent::Download | feedback::Intent::QuickDownload
                )
            })
    };
    let what = if profiles { "订阅" } else { "覆写" };
    let entries = view()
        .flex_1()
        .min_h(px(0.))
        .child(scroll().fade_edges().flex_1().child(dynamic(move || {
            let c = s.config().unwrap();
            let items = c.items(kind);
            let profile = managed.get();
            let q = s.filter.get().trim().to_lowercase();
            if profiles {
                if items.is_empty() {
                    return empty(
                        "还没有订阅",
                        "添加远程地址、本地 YAML、MESL 登录，或导入已有配置。",
                    );
                }
                let rows: Vec<_> = items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| activity::matches_filter(&q, string(item, "name")))
                    .map(|(i, _)| entry(s, &c, kind, i, &profile))
                    .collect();
                if rows.is_empty() {
                    return activity::clear_filter(s, what);
                }
                return stack().gap(px(10.)).children(rows);
            }
            let plugins = s.plugins.get();
            let managed_all = &plugins.managed_overrides;
            if items.is_empty() && managed_all.is_empty() {
                return empty(
                    "还没有文件覆写",
                    "使用 YAML、JavaScript 或 WireGuard 调整订阅配置。",
                );
            }
            let profile_item = c.item(Kind::Profile, &profile).ok();
            let managed_cards: Vec<_> = managed_all
                .iter()
                .filter(|item| {
                    q.is_empty()
                        || activity::matches_filter(&q, &item.name)
                        || activity::matches_filter(&q, &item.description)
                        || activity::matches_filter(&q, &item.summary)
                })
                .map(|item| managed_override_entry(s, item, &profile, profile_item.is_some()))
                .collect();
            let mut enabled = Vec::new();
            let mut disabled = Vec::new();
            for (i, item) in items.iter().enumerate() {
                if !activity::matches_filter(&q, string(item, "name")) {
                    continue;
                }
                let id = string(item, "id");
                let active = item["global"] == true
                    || profile_item.is_some_and(|p| array(p, "override").iter().any(|v| v == id));
                let card = entry(s, &c, kind, i, &profile);
                if active {
                    enabled.push(card);
                } else {
                    disabled.push(card);
                }
            }
            if enabled.is_empty() && disabled.is_empty() && managed_cards.is_empty() {
                return activity::clear_filter(s, what);
            }
            let separator = |label: &'static str| {
                row()
                    .gap(px(8.))
                    .child(secondary(label))
                    .child(view().h(px(1.)).flex_1().bg(border()))
            };
            if managed_cards.is_empty() {
                if enabled.is_empty() || disabled.is_empty() {
                    let rows = if enabled.is_empty() {
                        disabled
                    } else {
                        enabled
                    };
                    return stack().gap(px(10.)).children(rows);
                }
                return stack()
                    .gap(px(10.))
                    .child(separator("已启用"))
                    .children(enabled)
                    .child(separator("未启用").pt(px(4.)))
                    .children(disabled);
            }
            let mut list = stack().gap(px(10.));
            let mut has_section = false;
            if !enabled.is_empty() {
                list = list.child(separator("已启用")).children(enabled);
                has_section = true;
            }
            list = list
                .child(if has_section {
                    separator("插件托管").pt(px(4.))
                } else {
                    separator("插件托管")
                })
                .children(managed_cards);
            if !disabled.is_empty() {
                list = list
                    .child(separator("未启用").pt(px(4.)))
                    .children(disabled);
            } else if items.is_empty() && q.is_empty() {
                list = list.child(separator("文件覆写").pt(px(4.))).child(empty(
                    "还没有文件覆写",
                    "使用 YAML、JavaScript 或 WireGuard 调整订阅配置。",
                ));
            }
            list
        })));
    view()
        .flex_1()
        .min_h(px(0.))
        .gap_3()
        .child(if profiles {
            let toolbar = row()
                .gap(px(8.))
                .child(
                    button("新建聚合", move || {
                        s.panel.set(Some(Panel::Aggregate(None)))
                    })
                    .min_h(px(35.)),
                )
                .child(
                    disclosure(
                        "导入与备份",
                        move || backups.get(),
                        move || backups.update(|v| *v = !*v),
                    )
                    .min_h(px(35.)),
                );
            view()
                .gap(px(0.))
                .child(
                    page_header(s, Page::Profiles).child(spacer()).child(
                        row()
                            .gap(px(8.))
                            .child(toolbar.flex_shrink_0())
                            .child(
                                control("粘贴", move || paste_subscription(s))
                                    .size(px(35.))
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .bg(surface())
                                    .border_1()
                                    .border_color(outline())
                                    .hover(|s| s.bg(hover()))
                                    .child(icon(
                                        "M8 5H5v16h14V5h-3M8 3h8v4H8zM8 12h8M8 16h6",
                                        18.,
                                        ink(),
                                    ))
                                    .disabled(downloading),
                            )
                            .child(
                                primary_button("添加订阅", move || s.add(Kind::Profile))
                                    .disabled(downloading),
                            ),
                    ),
                )
                .child(when(
                    move || !s.preflight.with(String::is_empty),
                    move || settings::check_report(s).pb(px(12.)),
                ))
                .child(when(
                    move || backups.get(),
                    move || {
                        view().pb(px(12.)).child(
                            card()
                                .p(px(11.))
                                .gap_2()
                                .child(
                                    row()
                                        .flex_wrap()
                                        .child(
                                            button("从旧版导入", move || migrate(s))
                                                .disabled(move || s.running()),
                                        )
                                        .child(
                                            button("导入备份", move || restore(s))
                                                .disabled(move || s.running()),
                                        )
                                        .child(button("导出备份", move || backup(s))),
                                )
                                .child(secondary(move || {
                                    if s.running() {
                                        "导入前请先停止内核。运行期间仍可导出备份。"
                                    } else {
                                        "导入会替换当前配置，替换前会自动备份。"
                                    }
                                })),
                        )
                    },
                ))
                .child(
                    secondary(move || {
                        s.config().map_or_else(String::new, |c| {
                            let count = c.items(kind).len();
                            format!("共 {count} 份订阅")
                        })
                    })
                    .truncate(),
                )
        } else {
            let choices = move || {
                s.config().map_or_else(Vec::new, |c| {
                    c.items(Kind::Profile)
                        .iter()
                        .map(|p| {
                            nsh_base::SelectItem::new(
                                string(p, "id").to_owned(),
                                string(p, "name").to_owned(),
                            )
                        })
                        .collect()
                })
            };
            let open = move |global| {
                s.send(Action::RuleOverrides {
                    profile: managed.get(),
                    global,
                })
            };
            // The theme can replace the first frame before NSH mounts the
            // select. Bind it only once its host has survived layout.
            let mounted = signal(false);
            page_header(s, Page::Overrides).child(spacer()).child(
                row()
                    .gap(px(8.))
                    .child(secondary("管理订阅").flex_shrink_0())
                    .child(
                        view()
                            .h(px(38.))
                            .w(px(200.))
                            .min_w(px(120.))
                            .on_layout(move |_: &Bounds<Points>| mounted.set(true))
                            .child(when(
                                move || mounted.get(),
                                move || {
                                    rule_edits::picker(
                                        "管理订阅",
                                        choices,
                                        move || managed.get(),
                                        move |v| selection.set(v),
                                    )
                                },
                            )),
                    )
                    .child(button("全局规则", move || open(true)).flex_shrink_0())
                    .child(button("订阅规则", move || open(false)).flex_shrink_0())
                    .child(primary_button("添加覆写", move || s.add(kind)).flex_shrink_0()),
            )
        })
        .child(if profiles {
            row()
                .flex_1()
                .min_h(px(0.))
                .gap_3()
                .items_stretch()
                .child(entries.min_w(px(0.)))
                .child(preview::panel(s))
        } else {
            entries
        })
}
