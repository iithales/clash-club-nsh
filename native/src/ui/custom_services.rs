//! Custom service status probe management UI (icon rendering, list view, and
//! declarative / QuickJS rule editor with live proxy testing).
use super::*;
use crate::engine::{
    events::CustomServiceAction,
    probe::{
        CUSTOM_SERVICE_ICONS, CustomServiceSpec, DeclarativeMatchRules, HttpMethod, Report,
        ServiceId, Support,
        registry::{
            DEFAULT_MAX_BODY_KB, DEFAULT_TIMEOUT_MS, MAX_BODY_KB, MAX_CUSTOM_SERVICES,
            MAX_TIMEOUT_MS, MIN_TIMEOUT_MS,
        },
        starter_presets,
    },
};
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeMap, rc::Rc};

const ICON_OPTIONS: [(&str, &str, &str); 8] = [
    (
        "globe",
        "地球",
        "M12 2a10 10 0 1 0 0 20 10 10 0 1 0 0-20ZM2 12h20M12 2a15 15 0 0 1 0 20M12 2a15 15 0 0 0 0 20",
    ),
    (
        "sparkle",
        "星光",
        "M12 3l2.2 6.8L21 12l-6.8 2.2L12 21l-2.2-6.8L3 12l6.8-2.2Z",
    ),
    ("terminal", "终端", "M4 17l6-6-6-6M12 19h8"),
    ("play", "播放", "M6 4l14 8-14 8Z"),
    ("shield", "护盾", "M12 3 4 6v6c0 5 5 8 8 10 3-2 8-5 8-10V6z"),
    ("bolt", "闪电", "M13 2 4 14h7l-1 8 9-12h-7Z"),
    (
        "cloud",
        "云端",
        "M6 18a4.5 4.5 0 0 1-.6-9A6.5 6.5 0 0 1 18 8a5 5 0 1 1 .8 10H6Z",
    ),
    ("code", "代码", "M8 6l-6 6 6 6M16 6l6 6-6 6M14 4l-4 16"),
];

const COLOR_SWATCHES: [(Option<&str>, &str, u32); 7] = [
    (None, "默认", 0),
    (Some("#10A37F"), "翠绿", 0x10a37fff),
    (Some("#6366F1"), "靛蓝", 0x6366f1ff),
    (Some("#1FB8CD"), "青蓝", 0x1fb8cdff),
    (Some("#F59E0B"), "琥珀", 0xf59e0bff),
    (Some("#EC4899"), "玫红", 0xec4899ff),
    (Some("#EF4444"), "朱红", 0xef4444ff),
];

const PARSER_JS_TEMPLATE: &str = r#"function parse(res) {
  // res: { status, url, headers, body, json, delayMs }
  if (res.status === 403 || res.status === 451) {
    return { support: 'unsupported', detail: `HTTP ${res.status}` };
  }
  if (res.status >= 200 && res.status < 300) {
    const m = res.body.match(/^loc=([A-Z]{2})$/m);
    const region = m ? m[1] : undefined;
    if (region === 'CN') {
      return { support: 'unsupported', region, detail: 'unsupported-region' };
    }
    return { support: 'available', region };
  }
  return { support: 'failed', detail: `HTTP ${res.status}` };
}
"#;

fn icon_path(name: Option<&str>) -> &'static str {
    let key = name.unwrap_or("globe");
    ICON_OPTIONS
        .iter()
        .find(|(id, _, _)| *id == key)
        .map_or(ICON_OPTIONS[0].2, |(_, _, path)| *path)
}

fn parse_hex_rgba(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = u32::from_str_radix(hex, 16).ok()?;
    Some((rgb << 8) | 0xff)
}

fn legible_on_surface(color_rgba: u32) -> AdaptiveColor {
    let fg = AdaptiveColor::new(rgba(color_rgba), rgba(color_rgba));
    let bg = surface();
    fn adjust(fg: Hsla, bg: Hsla, minimum: f32) -> Hsla {
        let solid = fg.alpha(1.);
        if solid.contrast_ratio(bg) >= minimum {
            return solid;
        }
        let fallback = bg.readable_text();
        for i in 1..=10 {
            let candidate = fallback.mix_oklab(solid, i as f32 / 10.);
            if candidate.contrast_ratio(bg) >= minimum {
                return candidate;
            }
        }
        fallback
    }
    AdaptiveColor::new(adjust(fg.light, bg.light, 3.), adjust(fg.dark, bg.dark, 3.))
}

fn icon_tint(color_rgba: Option<u32>) -> AdaptiveColor {
    color_rgba.map(legible_on_surface).unwrap_or_else(accent)
}

pub(super) fn service_icon_view(
    spec: &CustomServiceSpec,
    size: impl Fn() -> Points + Copy + 'static,
) -> View {
    let path = icon_path(spec.icon.as_deref());
    let parsed_color = spec.color.as_deref().and_then(parse_hex_rgba);
    view()
        .flex_shrink_0()
        .size(size)
        .items_center()
        .justify_center()
        .child(
            icon(path, 18., move || icon_tint(parsed_color))
                .size(size)
                .flex_shrink_0(),
        )
}

fn url_host(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| raw.to_owned())
}

fn mode_pill(text: impl Into<String>, highlighted: bool) -> View {
    view()
        .flex_shrink_0()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(999.))
        .bg(inset())
        .child(
            label(text.into())
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if highlighted { accent() } else { muted() }),
        )
}

fn method_label(method: HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Head => "HEAD",
        HttpMethod::Post => "POST",
    }
}

fn starter_preset_button(s: State, preset: CustomServiceSpec) -> View {
    let name = preset.name.clone();
    let host = url_host(&preset.url);
    let icon_view = service_icon_view(&preset, || px(16.));
    control(format!("添加预设 {name}"), move || {
        s.send(Action::custom_service(CustomServiceAction::Save(
            preset.clone(),
        )));
    })
    .disabled(move || s.busy.get() || s.saving())
    .flex_row()
    .items_center()
    .gap(px(8.))
    .px(px(10.))
    .py(px(7.))
    .rounded(px(9.))
    .bg(style::canvas())
    .border_1()
    .border_color(border())
    .hover(|h| h.bg(hover()).border_color(outline()))
    .child(icon_view)
    .child(
        view()
            .gap(px(1.))
            .child(label(name).font_weight(FontWeight::MEDIUM))
            .child(secondary(host).text_size(px(11.))),
    )
}

pub(super) fn list_view(s: State) -> View {
    dynamic_view(move || {
        let services = s.custom_services.get();
        let presets = starter_presets();
        if services.is_empty() {
            let mut preset_row = row().flex_wrap().gap(px(8.));
            for preset in presets {
                preset_row = preset_row.child(starter_preset_button(s, preset));
            }
            return scrolled(
                stack().child(
                    card()
                        .p(px(16.))
                        .gap(px(12.))
                        .child(
                            view()
                                .gap(px(4.))
                                .child(heading("尚未添加自定义服务"))
                                .child(secondary(
                                    "支持声明式 HTTPS 规则或沙盒 QuickJS 解析脚本。保存后会自动出现在概览「服务状态」、右键「节点状态检测」与「定时筛选代理组」中。",
                                )),
                        )
                        .child(view().h(px(1.)).bg(border()))
                        .child(
                            view()
                                .gap(px(8.))
                                .child(secondary("一键添加常用预设").text_size(px(12.)))
                                .child(preset_row),
                        )
                        .child(
                            row().pt(px(2.)).child(primary_button("自定义新建", move || {
                                s.custom_service_test.set(None);
                                s.panel.set(Some(Panel::CustomServiceEditor(None)));
                            })),
                        ),
                ),
            );
        }

        let mut list = view().w_full().gap(px(6.));
        for spec in services.iter() {
            let id_toggle = spec.id.clone();
            let id_edit = spec.id.clone();
            let id_remove = spec.id.clone();
            let name = spec.name.clone();
            let name_toggle = spec.name.clone();
            let name_edit = spec.name.clone();
            let name_del = spec.name.clone();
            let name_del_label = spec.name.clone();
            let enabled = spec.enabled;
            let has_js = spec
                .parser_js
                .as_deref()
                .is_some_and(|js| !js.trim().is_empty());
            let subtitle = format!("custom:{}  ·  {}", spec.id, url_host(&spec.url));

            list = list.child(
                row()
                    .min_h(px(54.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(surface())
                    .border_1()
                    .border_color(border())
                    .gap(px(10.))
                    .child(service_icon_view(spec, || px(18.)))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(3.))
                            .child(
                                row()
                                    .gap(px(6.))
                                    .items_center()
                                    .child(
                                        label(name)
                                            .font_weight(FontWeight::MEDIUM)
                                            .min_w(px(0.))
                                            .truncate(),
                                    )
                                    .child(mode_pill(
                                        if has_js { "JS 解析" } else { "声明式规则" },
                                        has_js,
                                    ))
                                    .child(mode_pill(method_label(spec.method), false)),
                            )
                            .child(secondary(subtitle).text_size(px(11.5)).truncate()),
                    )
                    .child(
                        row()
                            .gap(px(6.))
                            .items_center()
                            .flex_shrink_0()
                            .child(
                                toggle(
                                    "切换自定义服务",
                                    move || enabled,
                                    move || {
                                        s.send(Action::custom_service(
                                            CustomServiceAction::Toggle(
                                                id_toggle.clone(),
                                                !enabled,
                                            ),
                                        ));
                                    },
                                )
                                .label(format!("切换自定义服务 {name_toggle}"))
                                .disabled(move || s.busy.get()),
                            )
                            .child(
                                button("编辑", move || {
                                    s.custom_service_test.set(None);
                                    s.panel.set(Some(Panel::CustomServiceEditor(Some(
                                        id_edit.clone(),
                                    ))));
                                })
                                .label(format!("编辑自定义服务 {name_edit}"))
                                .min_h(px(30.))
                                .py(px(3.))
                                .disabled(move || s.busy.get()),
                            )
                            .child(
                                button("删除", move || {
                                    s.confirm_destructive(
                                        format!("删除「{name_del}」"),
                                        "将永久删除该自定义服务（无法撤销），并从概览服务状态、右键节点检测与定时筛选条件中移除。",
                                        "删除服务",
                                        Action::custom_service(CustomServiceAction::Remove(
                                            id_remove.clone(),
                                        )),
                                    );
                                })
                                .label(format!("删除自定义服务 {name_del_label}"))
                                .min_h(px(30.))
                                .py(px(3.))
                                .disabled(move || s.busy.get()),
                            ),
                    ),
            );
        }

        let remaining_presets: Vec<CustomServiceSpec> = presets
            .into_iter()
            .filter(|preset| !services.iter().any(|existing| existing.id == preset.id))
            .collect();
        if !remaining_presets.is_empty() && services.len() < MAX_CUSTOM_SERVICES {
            let mut preset_row = row().flex_wrap().gap(px(8.));
            for preset in remaining_presets {
                preset_row = preset_row.child(starter_preset_button(s, preset));
            }
            list = list.child(
                view()
                    .pt(px(8.))
                    .gap(px(6.))
                    .child(secondary("快速添加更多预设").text_size(px(12.)))
                    .child(preset_row),
            );
        }

        view()
            .flex_1()
            .min_h(px(0.))
            .gap(px(10.))
            .child(
                secondary(format!(
                    "已配置 {} / {} 个自定义服务。启用的服务会自动出现在概览、右键节点检测与定时筛选代理组中。",
                    services.len(),
                    MAX_CUSTOM_SERVICES
                ))
                .text_size(px(12.)),
            )
            .child(scrolled(list))
    })
    .flex_1()
    .min_h(px(0.))
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(ch, ' ' | '-' | '_' | '.' | '/' | ':') && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 48 {
        out.truncate(48);
        while out.ends_with('-') {
            out.pop();
        }
    }
    if !out.is_empty() && !ServiceId::is_valid_custom_slug(&out) {
        const SUFFIX: &str = "-svc";
        let max_base = 48 - SUFFIX.len();
        if out.len() > max_base {
            out.truncate(max_base);
            while out.ends_with('-') {
                out.pop();
            }
        }
        out.push_str(SUFFIX);
    }
    out
}

fn format_statuses(list: &[u16]) -> String {
    list.iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_statuses(raw: &str, title: &str) -> Result<Vec<u16>> {
    let mut out = Vec::new();
    for token in raw.split([',', '，', ';', ' ', '\t', '\n', '\r']) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let code: u16 = token
            .parse()
            .with_context(|| format!("{title}包含无效的状态码：{token}"))?;
        ensure!(
            (100..=599).contains(&code),
            "{title}的状态码必须在 100–599 之间：{code}"
        );
        if !out.contains(&code) {
            out.push(code);
        }
    }
    Ok(out)
}

fn format_keywords(list: &[String]) -> String {
    list.join(", ")
}

fn parse_keywords(raw: &str) -> Vec<String> {
    raw.split([',', '，', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_regions(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in raw.split([',', '，', ' ', '\t', '\n', '\r']) {
        let token = token.trim().to_ascii_uppercase();
        if !token.is_empty() && !out.contains(&token) {
            out.push(token);
        }
    }
    out
}

fn format_headers(headers: &BTreeMap<String, String>) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_headers(raw: &str) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            bail!("请求头第 {} 行格式应为 Key: Value", idx + 1);
        };
        let key = key.trim();
        let value = value.trim();
        ensure!(!key.is_empty(), "请求头第 {} 行名称不能为空", idx + 1);
        map.insert(key.to_owned(), value.to_owned());
    }
    Ok(map)
}

fn support_meta(support: Support) -> (&'static str, AdaptiveColor) {
    match support {
        Support::Available => ("可用", good()),
        Support::Reachable => ("可达", good()),
        Support::Restricted => ("受限", accent()),
        Support::Unsupported => ("地区受限", danger()),
        Support::Timeout => ("超时", accent()),
        Support::Failed => ("失败", danger()),
    }
}

fn sanitize_inline(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(120)
        .collect()
}

fn format_test_report(report: &Report) -> View {
    let (status_text, status_color) = support_meta(report.support);
    let mut pills = row().flex_wrap().gap(px(6.)).items_center().child(
        view()
            .px(px(8.))
            .py(px(3.))
            .rounded(px(999.))
            .bg(
                if matches!(report.support, Support::Available | Support::Reachable) {
                    ok_bg()
                } else if matches!(report.support, Support::Restricted | Support::Timeout) {
                    tint()
                } else {
                    danger_bg()
                },
            )
            .child(
                label(status_text)
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(status_color),
            ),
    );
    if let Some(code) = report.status_code {
        pills = pills.child(mode_pill(format!("HTTP {code}"), false));
    }
    if let Some(ms) = report.delay_ms {
        pills = pills.child(secondary(format!("{ms} ms")).text_size(px(12.)));
    }
    if let Some(country) = report.country.as_deref() {
        pills = pills.child(secondary(format!("地区：{country}")).text_size(px(12.)));
    }
    if let Some(ip) = report.ip {
        pills = pills.child(secondary(format!("IP：{ip}")).text_size(px(12.)));
    }
    if let Some(node) = report.node.as_deref().filter(|n| !n.is_empty()) {
        pills = pills.child(secondary(format!("节点：{node}")).text_size(px(12.)));
    }
    let detail = report
        .detail
        .as_deref()
        .map(sanitize_inline)
        .filter(|s| !s.is_empty());

    let mut content = view().flex_1().min_w(px(0.)).gap(px(5.)).child(pills);
    if let Some(detail) = detail {
        content = content.child(secondary(format!("诊断详情：{detail}")).text_size(px(12.)));
    }
    content
}

fn test_result_card(s: State) -> View {
    dynamic_view(move || {
        let Some((_, outcome)) = s.custom_service_test.get() else {
            return view();
        };
        let dismiss = icon_button("关闭测试结果", CLOSE_ICON, muted(), move || {
            s.custom_service_test.set(None);
        });
        match outcome {
            None => card().p(px(12.)).border_color(selected_edge()).child(
                row()
                    .gap(px(8.))
                    .items_center()
                    .child(spinner(false))
                    .child(secondary("正在通过当前代理探测…").flex_1().truncate())
                    .child(dismiss),
            ),
            Some(Ok(report)) => card()
                .p(px(12.))
                .border_color(
                    if matches!(report.support, Support::Available | Support::Reachable) {
                        good()
                    } else if matches!(report.support, Support::Restricted | Support::Timeout) {
                        selected_edge()
                    } else {
                        danger()
                    },
                )
                .child(
                    row()
                        .gap(px(10.))
                        .items_start()
                        .child(format_test_report(&report))
                        .child(dismiss),
                ),
            Some(Err(err)) => card().p(px(12.)).border_color(danger()).child(
                row()
                    .gap(px(10.))
                    .items_start()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.))
                            .gap(px(4.))
                            .child(
                                label("测试失败")
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(danger()),
                            )
                            .child(secondary(sanitize_inline(&err)).text_size(px(12.))),
                    )
                    .child(dismiss),
            ),
        }
    })
}

fn form_label(title: &'static str, hint: &'static str) -> View {
    row()
        .gap(px(8.))
        .child(secondary(title).flex_1())
        .children((!hint.is_empty()).then(|| secondary(hint).text_size(px(11.5))))
}

#[derive(Clone, Copy)]
struct EditorForm {
    editing: bool,
    name: Signal<String>,
    slug: Signal<String>,
    last_auto_slug: Signal<String>,
    enabled: Signal<bool>,
    selected_icon: Signal<String>,
    color: Signal<String>,
    url: Signal<String>,
    method: Signal<HttpMethod>,
    timeout_ms: Signal<String>,
    max_body_kb: Signal<String>,
    follow_redirects: Signal<bool>,
    headers_text: Signal<String>,
    request_body: Signal<String>,
    use_js: Signal<bool>,
    available_statuses: Signal<String>,
    available_contains: Signal<String>,
    available_not_contains: Signal<String>,
    available_regex: Signal<String>,
    restricted_statuses: Signal<String>,
    unsupported_statuses: Signal<String>,
    restricted_contains: Signal<String>,
    unsupported_contains: Signal<String>,
    unsupported_regex: Signal<String>,
    region_regex: Signal<String>,
    region_header: Signal<String>,
    ip_regex: Signal<String>,
    blocked_regions: Signal<String>,
    parser_js: Signal<String>,
    req_advanced_open: Signal<bool>,
    restricted_open: Signal<bool>,
    extract_open: Signal<bool>,
}

impl EditorForm {
    fn from_spec(editing: bool, spec: Option<&CustomServiceSpec>) -> Self {
        let initial_name = spec.map_or_else(String::new, |c| c.name.clone());
        let initial_slug = spec.map_or_else(String::new, |c| c.id.clone());
        let headers_str = spec.map_or_else(String::new, |c| format_headers(&c.headers));
        let body_str = spec.and_then(|c| c.body.clone()).unwrap_or_default();
        let has_restricted = spec.is_some_and(|c| {
            !c.rules.restricted_statuses.is_empty()
                || !c.rules.unsupported_statuses.is_empty()
                || !c.rules.restricted_contains.is_empty()
                || !c.rules.unsupported_contains.is_empty()
                || c.rules
                    .unsupported_regex
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
        });
        let has_extract = spec.is_some_and(|c| {
            c.rules
                .region_regex
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || c.rules
                    .region_header
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || c.rules
                    .ip_regex
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || !c.rules.blocked_regions.is_empty()
        });
        let use_js = spec.is_some_and(|c| {
            c.parser_js
                .as_deref()
                .is_some_and(|js| !js.trim().is_empty())
        });
        let available_statuses = match spec {
            Some(c) => format_statuses(&c.rules.available_statuses),
            None => "200".to_owned(),
        };
        Self {
            editing,
            name: signal(initial_name),
            slug: signal(initial_slug.clone()),
            last_auto_slug: signal(initial_slug),
            enabled: signal(spec.is_none_or(|c| c.enabled)),
            selected_icon: signal(
                spec.and_then(|c| c.icon.clone())
                    .filter(|i| CUSTOM_SERVICE_ICONS.contains(&i.as_str()))
                    .unwrap_or_else(|| "globe".to_owned()),
            ),
            color: signal(spec.and_then(|c| c.color.clone()).unwrap_or_default()),
            url: signal(spec.map_or_else(String::new, |c| c.url.clone())),
            method: signal(spec.map_or(HttpMethod::Get, |c| c.method)),
            timeout_ms: signal(
                spec.map_or(DEFAULT_TIMEOUT_MS, |c| c.timeout_ms)
                    .to_string(),
            ),
            max_body_kb: signal(
                spec.map_or(DEFAULT_MAX_BODY_KB, |c| c.max_body_kb)
                    .to_string(),
            ),
            follow_redirects: signal(spec.is_none_or(|c| c.follow_redirects)),
            req_advanced_open: signal(!headers_str.is_empty() || !body_str.is_empty()),
            headers_text: signal(headers_str),
            request_body: signal(body_str),
            use_js: signal(use_js),
            available_statuses: signal(available_statuses),
            available_contains: signal(spec.map_or_else(String::new, |c| {
                format_keywords(&c.rules.available_contains)
            })),
            available_not_contains: signal(spec.map_or_else(String::new, |c| {
                format_keywords(&c.rules.available_not_contains)
            })),
            available_regex: signal(
                spec.and_then(|c| c.rules.available_regex.clone())
                    .unwrap_or_default(),
            ),
            restricted_statuses: signal(spec.map_or_else(String::new, |c| {
                format_statuses(&c.rules.restricted_statuses)
            })),
            unsupported_statuses: signal(spec.map_or_else(String::new, |c| {
                format_statuses(&c.rules.unsupported_statuses)
            })),
            restricted_contains: signal(spec.map_or_else(String::new, |c| {
                format_keywords(&c.rules.restricted_contains)
            })),
            unsupported_contains: signal(spec.map_or_else(String::new, |c| {
                format_keywords(&c.rules.unsupported_contains)
            })),
            unsupported_regex: signal(
                spec.and_then(|c| c.rules.unsupported_regex.clone())
                    .unwrap_or_default(),
            ),
            region_regex: signal(
                spec.and_then(|c| c.rules.region_regex.clone())
                    .unwrap_or_default(),
            ),
            region_header: signal(
                spec.and_then(|c| c.rules.region_header.clone())
                    .unwrap_or_default(),
            ),
            ip_regex: signal(
                spec.and_then(|c| c.rules.ip_regex.clone())
                    .unwrap_or_default(),
            ),
            blocked_regions: signal(
                spec.map_or_else(String::new, |c| format_keywords(&c.rules.blocked_regions)),
            ),
            parser_js: signal(spec.and_then(|c| c.parser_js.clone()).unwrap_or_default()),
            restricted_open: signal(has_restricted),
            extract_open: signal(has_extract),
        }
    }

    fn apply_preset(self, preset: &CustomServiceSpec) {
        self.name.set(preset.name.clone());
        if !self.editing {
            self.slug.set(preset.id.clone());
            self.last_auto_slug.set(preset.id.clone());
        }
        self.enabled.set(preset.enabled);
        self.selected_icon.set(
            preset
                .icon
                .clone()
                .filter(|i| CUSTOM_SERVICE_ICONS.contains(&i.as_str()))
                .unwrap_or_else(|| "globe".to_owned()),
        );
        self.color.set(preset.color.clone().unwrap_or_default());
        self.url.set(preset.url.clone());
        self.method.set(preset.method);
        self.timeout_ms.set(preset.timeout_ms.to_string());
        self.max_body_kb.set(preset.max_body_kb.to_string());
        self.follow_redirects.set(preset.follow_redirects);
        let headers_str = format_headers(&preset.headers);
        let body_str = preset.body.clone().unwrap_or_default();
        self.req_advanced_open
            .set(!headers_str.is_empty() || !body_str.is_empty());
        self.headers_text.set(headers_str);
        self.request_body.set(body_str);
        let use_js = preset
            .parser_js
            .as_deref()
            .is_some_and(|js| !js.trim().is_empty());
        self.use_js.set(use_js);
        self.available_statuses
            .set(format_statuses(&preset.rules.available_statuses));
        self.available_contains
            .set(format_keywords(&preset.rules.available_contains));
        self.available_not_contains
            .set(format_keywords(&preset.rules.available_not_contains));
        self.available_regex
            .set(preset.rules.available_regex.clone().unwrap_or_default());
        self.restricted_statuses
            .set(format_statuses(&preset.rules.restricted_statuses));
        self.unsupported_statuses
            .set(format_statuses(&preset.rules.unsupported_statuses));
        self.restricted_contains
            .set(format_keywords(&preset.rules.restricted_contains));
        self.unsupported_contains
            .set(format_keywords(&preset.rules.unsupported_contains));
        self.unsupported_regex
            .set(preset.rules.unsupported_regex.clone().unwrap_or_default());
        self.region_regex
            .set(preset.rules.region_regex.clone().unwrap_or_default());
        self.region_header
            .set(preset.rules.region_header.clone().unwrap_or_default());
        self.ip_regex
            .set(preset.rules.ip_regex.clone().unwrap_or_default());
        self.blocked_regions
            .set(format_keywords(&preset.rules.blocked_regions));
        self.parser_js
            .set(preset.parser_js.clone().unwrap_or_default());
        self.restricted_open.set(
            !preset.rules.restricted_statuses.is_empty()
                || !preset.rules.unsupported_statuses.is_empty()
                || !preset.rules.restricted_contains.is_empty()
                || !preset.rules.unsupported_contains.is_empty()
                || preset
                    .rules
                    .unsupported_regex
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
        );
        self.extract_open.set(
            preset
                .rules
                .region_regex
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || preset
                    .rules
                    .region_header
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || preset
                    .rules
                    .ip_regex
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || !preset.rules.blocked_regions.is_empty(),
        );
    }

    fn build(self, s: State, check_duplicate: bool) -> Result<CustomServiceSpec> {
        let name = self.name.get_untracked().trim().to_owned();
        ensure!(!name.is_empty(), "请填写自定义服务名称");
        let slug = self.slug.get_untracked().trim().to_ascii_lowercase();
        ensure!(
            !slug.is_empty(),
            "请填写服务 ID（仅支持小写字母、数字、-、_）"
        );
        if check_duplicate
            && !self.editing
            && s.custom_services
                .with_untracked(|list| list.iter().any(|c| c.id == slug))
        {
            bail!("已存在 ID 为「{slug}」的自定义服务，请修改服务 ID");
        }
        let timeout_ms: u32 = self
            .timeout_ms
            .get_untracked()
            .trim()
            .parse()
            .context("探测超时请填写 1000 至 15000 之间的整数（毫秒）")?;
        ensure!(
            (MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&timeout_ms),
            "探测超时请填写 {MIN_TIMEOUT_MS} 至 {MAX_TIMEOUT_MS} 之间的整数（毫秒）"
        );
        let max_body_kb: u16 = self
            .max_body_kb
            .get_untracked()
            .trim()
            .parse()
            .context("响应体上限请填写 0 至 512 之间的整数（KiB）")?;
        ensure!(
            max_body_kb <= MAX_BODY_KB,
            "响应体上限不能超过 {MAX_BODY_KB} KiB"
        );
        let method = self.method.get_untracked();
        let headers = parse_headers(&self.headers_text.get_untracked())?;
        let raw_body = self.request_body.get_untracked();
        let body = if method == HttpMethod::Post && !raw_body.is_empty() {
            Some(raw_body)
        } else {
            None
        };
        let color_raw = self.color.get_untracked().trim().to_owned();
        let color = (!color_raw.is_empty()).then_some(color_raw);
        let icon = Some(self.selected_icon.get_untracked());
        let use_js = self.use_js.get_untracked();
        let parser_js = if use_js {
            let script = self.parser_js.get_untracked();
            ensure!(
                !script.trim().is_empty(),
                "请填写 function parse(res) 解析脚本，或切换回声明式规则"
            );
            Some(script)
        } else {
            None
        };
        let rules = if use_js {
            DeclarativeMatchRules::default()
        } else {
            DeclarativeMatchRules {
                available_statuses: parse_statuses(
                    &self.available_statuses.get_untracked(),
                    "可用状态码",
                )?,
                restricted_statuses: parse_statuses(
                    &self.restricted_statuses.get_untracked(),
                    "受限状态码",
                )?,
                unsupported_statuses: parse_statuses(
                    &self.unsupported_statuses.get_untracked(),
                    "不支持状态码",
                )?,
                available_contains: parse_keywords(&self.available_contains.get_untracked()),
                available_not_contains: parse_keywords(
                    &self.available_not_contains.get_untracked(),
                ),
                available_regex: Some(self.available_regex.get_untracked())
                    .filter(|v| !v.trim().is_empty()),
                restricted_contains: parse_keywords(&self.restricted_contains.get_untracked()),
                unsupported_contains: parse_keywords(&self.unsupported_contains.get_untracked()),
                unsupported_regex: Some(self.unsupported_regex.get_untracked())
                    .filter(|v| !v.trim().is_empty()),
                region_regex: Some(self.region_regex.get_untracked())
                    .filter(|v| !v.trim().is_empty()),
                region_header: Some(self.region_header.get_untracked())
                    .filter(|v| !v.trim().is_empty()),
                ip_regex: Some(self.ip_regex.get_untracked()).filter(|v| !v.trim().is_empty()),
                blocked_regions: parse_regions(&self.blocked_regions.get_untracked()),
            }
        };
        let spec = CustomServiceSpec {
            id: slug,
            name,
            enabled: self.enabled.get_untracked(),
            icon,
            color,
            icon_label: None,
            url: self.url.get_untracked(),
            method,
            headers,
            body,
            timeout_ms,
            max_body_kb,
            follow_redirects: self.follow_redirects.get_untracked(),
            rules,
            parser_js,
        }
        .normalize();
        spec.validate()?;
        Ok(spec)
    }
}

pub(super) fn editor_panel(s: State, id: Option<String>) -> View {
    let editing = id.is_some();
    let existing = id.as_deref().and_then(|slug| {
        s.custom_services
            .with_untracked(|list| list.iter().find(|c| c.id == slug).cloned())
    });
    let go_back = move || {
        s.custom_service_test.set(None);
        s.services_tab.set(2);
        s.panel.set(Some(Panel::Services));
    };
    if editing && existing.is_none() {
        return forms::content_with_back(
            s,
            "编辑自定义服务",
            view(),
            card().child(secondary("该自定义服务已删除。")),
            go_back,
        );
    }

    let title = if editing {
        "编辑自定义服务"
    } else {
        "新增自定义服务"
    };
    let form = EditorForm::from_spec(editing, existing.as_ref());

    if !editing {
        effect(move || {
            let auto = slugify(&form.name.get());
            let prev = form.last_auto_slug.get_untracked();
            if form.slug.get_untracked() == prev {
                form.last_auto_slug.set(auto.clone());
                form.slug.set(auto);
            }
        });
    }

    let save_action = move || match form.build(s, true) {
        Ok(spec) => s.send(Action::custom_service(CustomServiceAction::Save(spec))),
        Err(err) => s.error(format!("{err:#}")),
    };
    let test_action = move || match form.build(s, false) {
        Ok(spec) => {
            let ticket = s.feedback.next();
            s.custom_service_test.set(Some((ticket, None)));
            s.send(Action::custom_service(CustomServiceAction::Test {
                ticket,
                spec,
                proxy: None,
            }));
        }
        Err(err) => s.error(format!("{err:#}")),
    };

    let actions = row()
        .gap(px(8.))
        .child(button("测试探测", test_action).disabled(move || {
            s.saving()
                || s.custom_service_test
                    .with(|st| matches!(st, Some((_, None))))
        }))
        .child(forms::submit(
            s,
            if editing {
                "保存服务"
            } else {
                "创建服务"
            },
            save_action,
        ));

    let preset_strip = (!editing).then(|| {
        let mut chips = row().flex_wrap().gap(px(6.));
        for preset in starter_presets() {
            let preset_rc = Rc::new(preset);
            let label_text = preset_rc.name.clone();
            let preset_click = Rc::clone(&preset_rc);
            chips = chips.child(
                button(label_text, move || {
                    s.custom_service_test.set(None);
                    form.apply_preset(&preset_click);
                })
                .min_h(px(28.))
                .py(px(3.)),
            );
        }
        row()
            .gap(px(8.))
            .flex_wrap()
            .child(secondary("从预设填充").flex_shrink_0())
            .child(chips)
    });

    let icon_picker = {
        let mut chips = row().flex_wrap().gap(px(6.));
        for (icon_id, icon_label, path) in ICON_OPTIONS {
            let selected = move || form.selected_icon.with(|cur| cur == icon_id);
            chips = chips.child(
                control(format!("图标 {icon_label}"), move || {
                    form.selected_icon.set(icon_id.to_owned());
                })
                .accessibility_state(move || selected_state(selected()))
                .flex_row()
                .items_center()
                .gap(px(5.))
                .px(px(9.))
                .min_h(px(30.))
                .border_1()
                .border_color(move || {
                    if selected() {
                        selected_edge()
                    } else {
                        border()
                    }
                })
                .bg(move || if selected() { tint() } else { surface() })
                .hover(|h| h.bg(hover()))
                .child(icon(path, 14., move || {
                    let custom_rgba = form.color.with(|c| parse_hex_rgba(c));
                    if selected() {
                        icon_tint(custom_rgba)
                    } else {
                        muted()
                    }
                }))
                .child(
                    label(icon_label)
                        .text_size(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || if selected() { accent() } else { muted() }),
                ),
            );
        }
        view().gap(px(6.)).child(secondary("服务图标")).child(chips)
    };

    let color_picker = {
        let mut swatches = row().flex_wrap().gap(px(6.)).items_center();
        for (hex, swatch_name, color_rgba) in COLOR_SWATCHES {
            let selected = move || {
                form.color.with(|cur| match hex {
                    None => cur.trim().is_empty(),
                    Some(target) => cur.trim().eq_ignore_ascii_case(target),
                })
            };
            let mut swatch_btn = control(format!("颜色 {swatch_name}"), move || {
                form.color.set(hex.map(str::to_owned).unwrap_or_default());
            })
            .accessibility_state(move || selected_state(selected()))
            .flex_row()
            .items_center()
            .gap(px(5.))
            .px(px(9.))
            .min_h(px(30.))
            .border_1()
            .border_color(move || {
                if selected() {
                    selected_edge()
                } else {
                    border()
                }
            })
            .bg(move || if selected() { tint() } else { surface() })
            .hover(|h| h.bg(hover()));
            if color_rgba != 0 {
                swatch_btn = swatch_btn.child(dot(legible_on_surface(color_rgba)).size(px(8.)));
            }
            swatch_btn = swatch_btn.child(
                label(swatch_name)
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || if selected() { accent() } else { muted() }),
            );
            swatches = swatches.child(swatch_btn);
        }
        swatches = swatches.child(
            input_box("自定义颜色", "#10A37F", form.color, false)
                .w(px(108.))
                .min_h(px(32.)),
        );
        view()
            .gap(px(6.))
            .child(form_label("图标颜色", "可选 #RRGGBB，留空沿用主题强调色"))
            .child(swatches)
    };

    let slug_field = if editing {
        view()
            .flex_1()
            .gap(px(6.))
            .child(form_label("服务 ID", "编辑时锁定以保持排序与筛选引用稳定"))
            .child(
                row()
                    .min_h(px(38.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .bg(inset())
                    .border_1()
                    .border_color(border())
                    .child(secondary(format!("custom:{}", form.slug.get_untracked())).truncate()),
            )
    } else {
        view()
            .flex_1()
            .gap(px(6.))
            .child(form_label("服务 ID", "小写字母、数字、-、_"))
            .child(text_field(
                "服务 ID",
                "例如：openai-api",
                form.slug,
                false,
                false,
            ))
    };

    let basic_section = section("基本信息")
        .child(
            row()
                .gap(px(10.))
                .child(
                    view()
                        .flex_1()
                        .gap(px(6.))
                        .child(form_label("服务名称", "显示在概览与检测列表"))
                        .child(text_field(
                            "服务名称",
                            "例如：OpenAI API",
                            form.name,
                            false,
                            !editing,
                        )),
                )
                .child(slug_field),
        )
        .child(icon_picker)
        .child(color_picker)
        .child(setting(
            "启用此服务",
            "关闭后保留规则但不参与概览、右键节点检测与定时筛选",
            toggle(
                "启用此服务",
                move || form.enabled.get(),
                move || form.enabled.update(|v| *v = !*v),
            ),
        ));

    let request_section = section("请求设置")
        .child(
            view()
                .gap(px(6.))
                .child(form_label("探测 URL", "仅限公网 HTTPS"))
                .child(text_field(
                    "探测 URL",
                    "https://api.example.com/status",
                    form.url,
                    false,
                    false,
                ))
                .child(
                    secondary("仅允许公网 HTTPS 地址，禁止本机与内网 IP；探测始终经由代理内核发出，不直连系统网络。")
                        .text_size(px(11.5)),
                ),
        )
        .child(
            row()
                .gap(px(10.))
                .items_end()
                .child(
                    view()
                        .flex_1()
                        .gap(px(6.))
                        .child(secondary("请求方法"))
                        .child(
                            row()
                                .gap(px(6.))
                                .child(chip(
                                    "GET",
                                    move || form.method.get() == HttpMethod::Get,
                                    move || form.method.set(HttpMethod::Get),
                                ))
                                .child(chip(
                                    "HEAD",
                                    move || form.method.get() == HttpMethod::Head,
                                    move || form.method.set(HttpMethod::Head),
                                ))
                                .child(chip(
                                    "POST",
                                    move || form.method.get() == HttpMethod::Post,
                                    move || form.method.set(HttpMethod::Post),
                                )),
                        ),
                )
                .child(field("超时 (ms)", "6000", form.timeout_ms, false).w(px(118.)))
                .child(field("响应体上限 (KiB)", "64", form.max_body_kb, false).w(px(126.))),
        )
        .child(setting(
            "跟随重定向",
            "最多跟随 3 次公网 HTTPS 重定向；跨源跳转自动剥离自定义请求头",
            toggle(
                "跟随重定向",
                move || form.follow_redirects.get(),
                move || form.follow_redirects.update(|v| *v = !*v),
            ),
        ))
        .child(row().child(disclosure(
            "请求头与请求体",
            move || form.req_advanced_open.get(),
            move || form.req_advanced_open.update(|v| *v = !*v),
        )))
        .child(when(
            move || form.req_advanced_open.get(),
            move || {
                view()
                    .gap(px(10.))
                    .child(
                        view()
                            .gap(px(6.))
                            .child(form_label(
                                "自定义请求头（每行 Key: Value）",
                                "最多 8 项，禁止 Host 等保留头",
                            ))
                            .child(
                                area(
                                    "自定义请求头",
                                    "Accept: application/json\nX-Custom: value",
                                    form.headers_text,
                                )
                                .min_h(px(88.))
                                .h(px(96.)),
                            ),
                    )
                    .child(
                        when(
                            move || form.method.get() == HttpMethod::Post,
                            move || {
                                view()
                                    .gap(px(6.))
                                    .child(form_label("POST 请求体", "最大 8 KiB"))
                                    .child(
                                        area(
                                            "POST 请求体",
                                            "{\"ping\": true}",
                                            form.request_body,
                                        )
                                        .min_h(px(88.))
                                        .h(px(96.)),
                                    )
                            },
                        )
                        .otherwise(move || {
                            secondary("仅 POST 请求支持填写请求体。").text_size(px(11.5))
                        }),
                    )
            },
        ));

    let rules_section = section("判定规则")
        .child(
            row()
                .gap(px(8.))
                .child(chip(
                    "声明式规则",
                    move || !form.use_js.get(),
                    move || form.use_js.set(false),
                ))
                .child(chip(
                    "JS 自定义解析",
                    move || form.use_js.get(),
                    move || form.use_js.set(true),
                )),
        )
        .child(dynamic(move || {
            if form.use_js.get() {
                return view()
                    .gap(px(8.))
                    .child(
                        row()
                            .gap(px(8.))
                            .items_center()
                            .child(
                                secondary(
                                    "沙盒 QuickJS 执行（限时 500ms，无网络/文件权限）。输入 res: { status, url, headers, body, json, delayMs }，返回 { support, region?, ip?, detail? }。",
                                )
                                .text_size(px(11.5))
                                .flex_1(),
                            )
                            .child(
                                button("插入示例模板", move || {
                                    form.parser_js.set(PARSER_JS_TEMPLATE.to_owned());
                                })
                                .min_h(px(28.))
                                .py(px(3.)),
                            ),
                    )
                    .child(
                        area(
                            "JS 解析脚本",
                            "function parse(res) { return { support: 'available' }; }",
                            form.parser_js,
                        )
                        .min_h(px(200.))
                        .h(px(220.)),
                    );
            }
            view()
                .gap(px(10.))
                .child(
                    row()
                        .gap(px(10.))
                        .child(
                            field(
                                "可用状态码",
                                "例如：200, 204（留空默认 2xx）",
                                form.available_statuses,
                                false,
                            )
                            .flex_1(),
                        )
                        .child(
                            field(
                                "可用正则（可选）",
                                r#"例如："ok"\s*:\s*true"#,
                                form.available_regex,
                                false,
                            )
                            .flex_1(),
                        ),
                )
                .child(
                    row()
                        .gap(px(10.))
                        .child(
                            field(
                                "可用包含关键字（逗号分隔）",
                                "例如：status, ok",
                                form.available_contains,
                                false,
                            )
                            .flex_1(),
                        )
                        .child(
                            field(
                                "可用不包含关键字（逗号分隔）",
                                "例如：blocked, denied",
                                form.available_not_contains,
                                false,
                            )
                            .flex_1(),
                        ),
                )
                .child(row().child(disclosure(
                    "受限与不支持判定",
                    move || form.restricted_open.get(),
                    move || form.restricted_open.update(|v| *v = !*v),
                )))
                .child(when(
                    move || form.restricted_open.get(),
                    move || {
                        view()
                            .gap(px(10.))
                            .child(
                                row()
                                    .gap(px(10.))
                                    .child(
                                        field(
                                            "受限状态码",
                                            "例如：401, 403, 429",
                                            form.restricted_statuses,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field(
                                            "不支持状态码",
                                            "例如：451",
                                            form.unsupported_statuses,
                                            false,
                                        )
                                        .flex_1(),
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(10.))
                                    .child(
                                        field(
                                            "受限关键字（逗号分隔）",
                                            "例如：captcha, rate limit",
                                            form.restricted_contains,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field(
                                            "不支持关键字（逗号分隔）",
                                            "例如：unsupported_country",
                                            form.unsupported_contains,
                                            false,
                                        )
                                        .flex_1(),
                                    ),
                            )
                            .child(field(
                                "不支持正则（可选）",
                                "例如：not available in your (country|region)",
                                form.unsupported_regex,
                                false,
                            ))
                    },
                ))
                .child(row().child(disclosure(
                    "地区与 IP 提取",
                    move || form.extract_open.get(),
                    move || form.extract_open.update(|v| *v = !*v),
                )))
                .child(when(
                    move || form.extract_open.get(),
                    move || {
                        view()
                            .gap(px(10.))
                            .child(
                                row()
                                    .gap(px(10.))
                                    .child(
                                        field(
                                            "地区正则（捕获组 1）",
                                            "例如：(?m)^loc=([A-Za-z]{2})$",
                                            form.region_regex,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field(
                                            "地区响应头（可选）",
                                            "例如：CF-IPCountry",
                                            form.region_header,
                                            false,
                                        )
                                        .flex_1(),
                                    ),
                            )
                            .child(
                                row()
                                    .gap(px(10.))
                                    .child(
                                        field(
                                            "IP 正则（捕获组 1）",
                                            r"例如：(?m)^ip=([^\r\n]+)$",
                                            form.ip_regex,
                                            false,
                                        )
                                        .flex_1(),
                                    )
                                    .child(
                                        field(
                                            "不支持地区码（逗号分隔）",
                                            "例如：CN, HK, MO, RU",
                                            form.blocked_regions,
                                            false,
                                        )
                                        .flex_1(),
                                    ),
                            )
                    },
                ))
        }));

    forms::content_with_back(
        s,
        title,
        actions,
        scrolled(
            stack()
                .child(test_result_card(s))
                .children(preset_strip)
                .child(basic_section)
                .child(request_section)
                .child(rules_section),
        ),
        go_back,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_options_cover_all_registry_icons_and_slugify_avoids_collisions() {
        for name in CUSTOM_SERVICE_ICONS {
            assert!(
                ICON_OPTIONS.iter().any(|(id, _, _)| id == name),
                "missing icon definition for {name}"
            );
        }
        assert_eq!(slugify("OpenAI API"), "openai-api");
        assert_eq!(slugify("Google"), "google-svc");
        assert_eq!(slugify("Exit"), "exit-svc");
        assert!(ServiceId::is_valid_custom_slug(&slugify("My Service 2.0")));
    }

    #[test]
    fn status_header_and_hex_parsers_handle_valid_and_invalid_inputs() {
        assert_eq!(
            parse_statuses("200, 204， 200\n404", "可用状态码").unwrap(),
            vec![200, 204, 404]
        );
        assert!(parse_statuses("99", "可用状态码").is_err());
        assert!(parse_statuses("abc", "可用状态码").is_err());
        let headers = parse_headers("Accept: application/json\nX-Test: a:b").unwrap();
        assert_eq!(
            headers.get("Accept").map(String::as_str),
            Some("application/json")
        );
        assert_eq!(headers.get("X-Test").map(String::as_str), Some("a:b"));
        assert!(parse_headers("InvalidHeaderLine").is_err());
        assert_eq!(parse_hex_rgba("#10A37F"), Some(0x10a37fff));
        assert_eq!(parse_hex_rgba("10A37F"), None);
        assert_eq!(parse_hex_rgba("#12345"), None);
    }

    #[test]
    fn parser_js_template_passes_quickjs_validation() {
        crate::engine::probe::executor::validate_parser_js(PARSER_JS_TEMPLATE).unwrap();
    }
}
