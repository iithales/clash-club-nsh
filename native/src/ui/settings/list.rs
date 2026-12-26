use super::*;

const INSET: f32 = 18.;
const ICON: f32 = 29.;
const GAP: f32 = 12.;

pub(in crate::ui) fn page(content: View) -> View {
    let background = style::canvas();
    // Give borderless groups more separation in dark mode without tinting the navigation.
    let dark = Hsla::black().mix_oklab(background.dark, 0.16);
    view()
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .items_center()
        .bg(AdaptiveColor::new(background.light, dark))
        .child(content.w_full().max_w(px(940.)))
}

#[derive(Clone, Copy)]
pub(in crate::ui) enum Badge {
    Blue,
    Teal,
    Amber,
    Violet,
    Gray,
}

impl Badge {
    pub(in crate::ui) fn icon(self, path: &str) -> View {
        let fill = match self {
            Self::Blue => 0x287ce8ff,
            Self::Teal => 0x008d98ff,
            Self::Amber => 0xbb770bff,
            Self::Violet => 0x7562d9ff,
            Self::Gray => 0x777d8eff,
        };
        view()
            .size(px(ICON))
            .flex_shrink_0()
            .rounded(px(8.))
            .bg(rgba(fill))
            .items_center()
            .justify_center()
            .child(icon(path, 18., white()))
    }
}

pub(in crate::ui) fn panel() -> View {
    view()
        .px(px(INSET))
        .bg(surface())
        .rounded(px(21.))
        .flex_shrink_0()
}

pub(in crate::ui) fn group(title: &'static str, content: View) -> View {
    view()
        .flex_shrink_0()
        .gap(px(7.))
        .child(
            heading(title)
                .text_size(px(13.))
                .text_color(muted())
                .mx(px(INSET)),
        )
        .child(panel().child(content))
}

pub(in crate::ui) fn form() -> View {
    view().py(px(14.)).gap(px(10.))
}

pub(in crate::ui) fn note(text: impl IntoReactive<SharedString>) -> Text {
    secondary(text).mx(px(INSET))
}

pub(in crate::ui) fn separator() -> View {
    view().h(px(1.)).bg(border()).flex_shrink_0()
}

pub(in crate::ui) fn icon_separator() -> View {
    separator().ml(px(ICON + GAP))
}

pub(in crate::ui) fn rows(items: impl IntoIterator<Item = View>) -> View {
    separated(items, separator)
}

pub(super) fn entries(items: impl IntoIterator<Item = View>) -> View {
    separated(items, icon_separator)
}

fn separated(items: impl IntoIterator<Item = View>, line: fn() -> View) -> View {
    let mut body = view();
    for (index, item) in items.into_iter().enumerate() {
        if index != 0 {
            body = body.child(line());
        }
        body = body.child(item);
    }
    body
}

pub(in crate::ui) fn item(
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    action: impl IntoElement,
) -> View {
    let mut caption = view().gap(px(2.)).min_w(px(0.)).flex_1().child(
        label(title.into())
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM),
    );
    let detail = detail.into();
    if !detail.is_empty() {
        caption = caption.child(secondary(detail));
    }
    row()
        .gap(px(GAP))
        .min_h(px(46.))
        .py(px(8.))
        .child(caption)
        .child(action)
}

pub(in crate::ui) fn entry(badge: View, content: View) -> View {
    row()
        .gap(px(GAP))
        .min_h(px(50.))
        .child(badge)
        .child(content.flex_1().min_w(px(0.)))
}

pub(in crate::ui) fn action(title: impl Into<String>, click: impl Fn() + 'static) -> View {
    control(title, click)
        .border(px(0.))
        .rounded(px(14.))
        .mx(px(-10.))
        .px(px(10.))
        .hover(|h| h.bg(hover()))
}

pub(in crate::ui) fn chevron() -> Svg {
    icon("M9 5l7 7-7 7", 16., muted())
}

pub(super) fn picker<const N: usize>(
    choices: [(&'static str, &'static str); N],
    active: impl Fn(&str) -> bool + 'static,
    choose: impl Fn(&'static str) + Copy + 'static,
    locked: impl Fn() -> bool + Copy + 'static,
) -> View {
    let targets = choices.map(|_| element_ref());
    let selected = computed(move || choices.iter().position(|(id, _)| active(id)));
    let highlight = Indicator::new();
    row()
        .relative()
        .p(px(3.))
        .gap(px(0.))
        .bg(inset())
        .rounded(px(16.))
        .child(
            highlight
                .background(selected, targets)
                .top(px(3.))
                .bottom(px(3.))
                .rounded(px(13.))
                .bg(AdaptiveColor::new(surface().light, outline().dark)),
        )
        .children(choices.into_iter().enumerate().map(|(i, (key, title))| {
            control(title, move || choose(key))
                .disabled(locked)
                .element_ref(&targets[i])
                .accessibility_state(move || selected_state(selected.get() == Some(i)))
                .min_w(px(61.))
                .px(px(9.))
                .h(px(27.))
                .rounded(px(13.))
                .justify_center()
                .items_center()
                .hover(|h| h.opacity(0.78))
                .child(
                    label(title)
                        .font_weight(FontWeight::MEDIUM)
                        .bind_color(&highlight.color(i as f32, muted(), ink())),
                )
        }))
}

fn switch_accent(color: Hsla) -> Hsla {
    // Near-black system accents can be saturated in HSL but still look gray.
    let chroma = (1. - (2. * color.l - 1.).abs()) * color.s;
    if chroma < 0.1 {
        rgba(0x3185ffff).into()
    } else {
        color
    }
}

pub(in crate::ui) fn switch(
    title: &'static str,
    enabled: impl Fn() -> bool + Copy + 'static,
    click: impl Fn() + 'static,
) -> View {
    let active = selected_edge().map(switch_accent);
    control(title, click)
        .role(AccessibilityRole::Switch)
        .accessibility_state(move || switch_state(enabled()))
        .flex_shrink_0()
        .h(px(34.))
        .justify_center()
        .items_center()
        .child(switch_track(
            enabled,
            (42., 25., 21.),
            active,
            switch_off(),
            thumb(),
        ))
}

#[test]
fn settings_switch_preserves_colorful_accents_and_replaces_neutrals() {
    let blue = rgba(0x3185ffff).to_hsla();
    let orange = rgba(0xff852cff).to_hsla();
    assert_eq!(switch_accent(rgba(0x010000ff).to_hsla()), blue);
    assert_eq!(switch_accent(rgba(0x858585ff).to_hsla()), blue);
    assert_eq!(switch_accent(orange), orange);
}
