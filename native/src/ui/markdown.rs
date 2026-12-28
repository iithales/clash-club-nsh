//! Zero-dependency lightweight Markdown renderer for GitHub release notes.
//! Maps common Markdown blocks and inline spans directly onto native `nsh-core`
//! `View` and nested `Text` elements without embedding a WebView or extra crates.
use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Block {
    Heading {
        level: u8,
        text: String,
    },
    Bullet {
        indent: u8,
        text: String,
    },
    Ordered {
        indent: u8,
        marker: String,
        text: String,
    },
    Quote(String),
    Code(String),
    Rule,
    Paragraph(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Inline {
    Text(String),
    Bold(String),
    Italic(String),
    Strike(String),
    Code(String),
    Link { text: String, url: String },
}

fn is_rule(trimmed: &str) -> bool {
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    let text = rest.strip_prefix(' ')?.trim();
    if text.is_empty() {
        return None;
    }
    let text = text.trim_end_matches('#').trim_end();
    Some((hashes as u8, text))
}

fn leading_indent(line: &str) -> (u8, &str) {
    let spaces = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .fold(0usize, |acc, b| acc + if b == b'\t' { 2 } else { 1 });
    let rest = line.trim_start_matches([' ', '\t']);
    ((spaces / 2).min(3) as u8, rest)
}

fn parse_bullet(line: &str) -> Option<(u8, &str)> {
    let (indent, rest) = leading_indent(line);
    let body = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))?;
    Some((indent, body.trim_end()))
}

fn parse_ordered(line: &str) -> Option<(u8, String, &str)> {
    let (indent, rest) = leading_indent(line);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after = &rest[digits..];
    let body = after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix(") "))?;
    Some((indent, format!("{}.", &rest[..digits]), body.trim_end()))
}

fn parse_blocks(src: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i].trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }
        if let Some(fence) = trimmed
            .strip_prefix("```")
            .or_else(|| trimmed.strip_prefix("~~~"))
        {
            let marker = if trimmed.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            let _ = fence;
            i += 1;
            let mut code = Vec::new();
            while i < lines.len() {
                let line = lines[i].trim_end_matches('\r');
                if line.trim_start().starts_with(marker) {
                    i += 1;
                    break;
                }
                code.push(line);
                i += 1;
            }
            blocks.push(Block::Code(code.join("\n")));
            continue;
        }
        if is_rule(trimmed) {
            blocks.push(Block::Rule);
            i += 1;
            continue;
        }
        if let Some((level, text)) = parse_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                text: text.to_owned(),
            });
            i += 1;
            continue;
        }
        if trimmed.starts_with('>') {
            let mut quote = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_end_matches('\r').trim();
                let Some(rest) = t.strip_prefix('>') else {
                    break;
                };
                quote.push(rest.strip_prefix(' ').unwrap_or(rest));
                i += 1;
            }
            blocks.push(Block::Quote(quote.join("\n")));
            continue;
        }
        if let Some((indent, body)) = parse_bullet(raw) {
            blocks.push(Block::Bullet {
                indent,
                text: body.to_owned(),
            });
            i += 1;
            continue;
        }
        if let Some((indent, marker, body)) = parse_ordered(raw) {
            blocks.push(Block::Ordered {
                indent,
                marker,
                text: body.to_owned(),
            });
            i += 1;
            continue;
        }
        let mut para = vec![trimmed];
        i += 1;
        while i < lines.len() {
            let next_raw = lines[i].trim_end_matches('\r');
            let next = next_raw.trim();
            if next.is_empty()
                || next.starts_with("```")
                || next.starts_with("~~~")
                || next.starts_with('>')
                || is_rule(next)
                || parse_heading(next).is_some()
                || parse_bullet(next_raw).is_some()
                || parse_ordered(next_raw).is_some()
            {
                break;
            }
            para.push(next);
            i += 1;
        }
        blocks.push(Block::Paragraph(para.join("\n")));
    }
    blocks
}

fn is_safe_url(url: &str) -> bool {
    let trimmed = url.trim();
    (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && !trimmed.chars().any(char::is_control)
        && !trimmed.contains(char::is_whitespace)
}

fn push_text(out: &mut Vec<Inline>, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(Inline::Text(prev)) = out.last_mut() {
        prev.push_str(text);
    } else {
        out.push(Inline::Text(text.to_owned()));
    }
}

fn parse_link(s: &str) -> Option<(Inline, usize)> {
    let rest = s.strip_prefix('[')?;
    let mut depth = 0usize;
    let mut close_bracket = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    close_bracket = Some(idx);
                    break;
                }
                depth -= 1;
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close_bracket = close_bracket?;
    let label_text = &rest[..close_bracket];
    let after_bracket = &rest[close_bracket + 1..];
    let url_start = after_bracket.strip_prefix('(')?;
    let mut paren_depth = 0usize;
    let mut close_paren = None;
    for (idx, ch) in url_start.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                if paren_depth == 0 {
                    close_paren = Some(idx);
                    break;
                }
                paren_depth -= 1;
            }
            '\n' => return None,
            _ => {}
        }
    }
    let close_paren = close_paren?;
    let raw_url = url_start[..close_paren].trim();
    let consumed = 1 + close_bracket + 1 + 1 + close_paren + 1;
    if label_text.is_empty() || !is_safe_url(raw_url) {
        return None;
    }
    Some((
        Inline::Link {
            text: label_text.to_owned(),
            url: raw_url.to_owned(),
        },
        consumed,
    ))
}

fn parse_bare_url(s: &str) -> Option<(Inline, usize)> {
    if !(s.starts_with("https://") || s.starts_with("http://")) {
        return None;
    }
    let mut end = s
        .find(|c: char| {
            c.is_whitespace()
                || matches!(c, '<' | '>' | '"' | '\'' | '（' | '）' | '，' | '。' | '；')
        })
        .unwrap_or(s.len());
    while end > 8 {
        let last = s[..end].chars().next_back()?;
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?' | ')') {
            if last == ')' && s[..end].matches('(').count() >= s[..end].matches(')').count() {
                break;
            }
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    let url = &s[..end];
    if !is_safe_url(url) {
        return None;
    }
    Some((
        Inline::Link {
            text: url.to_owned(),
            url: url.to_owned(),
        },
        end,
    ))
}

fn parse_delimited<'a>(s: &'a str, marker: &str) -> Option<(&'a str, usize)> {
    let rest = s.strip_prefix(marker)?;
    if rest.starts_with(char::is_whitespace) {
        return None;
    }
    let end = rest.find(marker)?;
    if end == 0 {
        return None;
    }
    let inner = &rest[..end];
    if inner.ends_with(char::is_whitespace) || inner.contains('\n') {
        return None;
    }
    Some((inner, marker.len() + end + marker.len()))
}

fn parse_inlines(src: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < src.len() {
        let rest = &src[i..];
        if let Some(after_tick) = rest.strip_prefix('`')
            && let Some(end) = after_tick.find('`')
            && end > 0
            && !after_tick[..end].contains('\n')
        {
            out.push(Inline::Code(after_tick[..end].to_owned()));
            i += 1 + end + 1;
            continue;
        }
        if rest.starts_with('[')
            && let Some((link, len)) = parse_link(rest)
        {
            out.push(link);
            i += len;
            continue;
        }
        if (rest.starts_with("https://") || rest.starts_with("http://"))
            && let Some((link, len)) = parse_bare_url(rest)
        {
            out.push(link);
            i += len;
            continue;
        }
        if let Some((inner, len)) =
            parse_delimited(rest, "**").or_else(|| parse_delimited(rest, "__"))
        {
            out.push(Inline::Bold(inner.to_owned()));
            i += len;
            continue;
        }
        if let Some((inner, len)) = parse_delimited(rest, "~~") {
            out.push(Inline::Strike(inner.to_owned()));
            i += len;
            continue;
        }
        if rest.starts_with('*')
            && !rest.starts_with("**")
            && let Some((inner, len)) = parse_delimited(rest, "*")
        {
            out.push(Inline::Italic(inner.to_owned()));
            i += len;
            continue;
        }
        let step = rest.chars().next().map_or(1, char::len_utf8);
        let next_special = rest[step..]
            .find(['`', '[', '*', '_', '~', 'h'])
            .map_or(rest.len(), |pos| pos + step);
        push_text(&mut out, &rest[..next_special]);
        i += next_special;
    }
    out
}

fn render_inlines(s: State, src: &str, base_size: f32, base_color: AdaptiveColor) -> Text {
    render_inlines_depth(s, src, base_size, base_color, 0)
}

fn render_inlines_depth(
    s: State,
    src: &str,
    base_size: f32,
    base_color: AdaptiveColor,
    depth: u8,
) -> Text {
    let spans = parse_inlines(src);
    let mut container = text("")
        .text_size(px(base_size))
        .line_height(px(base_size * 1.56))
        .text_color(base_color);
    for span in spans {
        let part = match span {
            Inline::Text(content) => text(content),
            Inline::Bold(content) => {
                if depth < 2
                    && (content.contains('`') || content.contains('[') || content.contains("http"))
                {
                    render_inlines_depth(s, &content, base_size, base_color, depth + 1)
                        .font_weight(FontWeight::SEMIBOLD)
                } else {
                    text(content).font_weight(FontWeight::SEMIBOLD)
                }
            }
            Inline::Italic(content) => text(content).italic(),
            Inline::Strike(content) => text(content).line_through().text_color(muted()),
            Inline::Code(content) => text(format!(" {content} "))
                .font_family("monospace")
                .text_size(px((base_size - 1.).max(11.)))
                .text_color(accent())
                .bg(inset())
                .rounded(px(4.)),
            Inline::Link {
                text: label_text,
                url,
            } => {
                let target = url.clone();
                let (display, mono) = match label_text
                    .strip_prefix('`')
                    .and_then(|v| v.strip_suffix('`'))
                    .filter(|v| !v.is_empty() && !v.contains('`'))
                {
                    Some(code) => (code.to_owned(), true),
                    None => (label_text, false),
                };
                let mut link = text(display)
                    .text_color(accent())
                    .underline()
                    .underline_offset(px(2.))
                    .cursor_pointer()
                    .role(AccessibilityRole::Link)
                    .on_press(move || {
                        let url = target.clone();
                        spawn(async move {
                            if !open_url(url.clone()).await {
                                s.error(format!("无法打开浏览器，请访问 {url}"));
                            }
                        });
                    });
                if mono {
                    link = link
                        .font_family("monospace")
                        .text_size(px((base_size - 1.).max(11.)));
                }
                link
            }
        };
        container = container.child(part);
    }
    container
}

pub(super) fn render(s: State, src: &str) -> View {
    let blocks = parse_blocks(src);
    let mut root = view().gap(px(7.)).w_full();
    for (idx, block) in blocks.into_iter().enumerate() {
        let item = match block {
            Block::Heading {
                level,
                text: content,
            } => {
                let size = match level {
                    1 => 15.5,
                    2 => 14.0,
                    _ => 13.0,
                };
                let mut h = view().child(
                    render_inlines(s, &content, size, ink()).font_weight(FontWeight::SEMIBOLD),
                );
                if idx > 0 {
                    h = h.pt(px(4.));
                }
                if level <= 2 {
                    h = h.pb(px(3.)).border_b_1().border_color(border());
                }
                h
            }
            Block::Bullet {
                indent,
                text: content,
            } => view()
                .flex_row()
                .items_baseline()
                .gap(px(7.))
                .pl(px(f32::from(indent) * 14. + 2.))
                .child(
                    text("•")
                        .text_size(px(12.5))
                        .line_height(px(19.5))
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent())
                        .flex_shrink_0(),
                )
                .child(
                    render_inlines(s, &content, 12.5, ink())
                        .flex_1()
                        .min_w(px(0.)),
                ),
            Block::Ordered {
                indent,
                marker,
                text: content,
            } => view()
                .flex_row()
                .items_baseline()
                .gap(px(7.))
                .pl(px(f32::from(indent) * 14. + 2.))
                .child(
                    text(marker)
                        .text_size(px(12.))
                        .line_height(px(19.5))
                        .text_color(muted())
                        .flex_shrink_0(),
                )
                .child(
                    render_inlines(s, &content, 12.5, ink())
                        .flex_1()
                        .min_w(px(0.)),
                ),
            Block::Quote(content) => view()
                .flex_row()
                .items_stretch()
                .gap(px(10.))
                .py(px(2.))
                .child(
                    view()
                        .w(px(3.))
                        .rounded(px(2.))
                        .bg(selected_edge())
                        .flex_shrink_0(),
                )
                .child(
                    render_inlines(s, &content, 12.5, muted())
                        .flex_1()
                        .min_w(px(0.)),
                ),
            Block::Code(code) => view()
                .p(px(10.))
                .rounded(px(8.))
                .bg(inset())
                .border_1()
                .border_color(border())
                .child(
                    text(code)
                        .font_family("monospace")
                        .text_size(px(11.5))
                        .line_height(px(17.5))
                        .text_color(ink()),
                ),
            Block::Rule => view().h(px(1.)).my(px(4.)).bg(border()),
            Block::Paragraph(content) => view().child(render_inlines(s, &content, 12.5, ink())),
        };
        root = root.child(item);
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_release_notes_blocks_and_inlines() {
        let src = "\
## v4.2.2 更新内容

- [下载 macOS Apple Silicon (aarch64) 安装包](https://github.com/kalicyh/clash-club-nsh/releases/download/v4.2.2/app.pkg)
- [下载 Arch 安装包](https://github.com/kalicyh/clash-club-nsh/releases/download/v4.2.2/app.pkg.tar.zst)（`sudo pacman -U app.pkg.tar.zst`，含 **TUN** 权限）

> 提示：请先退出旧版。

```sh
echo ok
```

---

普通段落，含 [非法协议](javascript:alert(1)) 与裸链 https://example.com/a。";

        let blocks = parse_blocks(src);
        assert_eq!(blocks.len(), 7);
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 2,
                text: "v4.2.2 更新内容".into()
            }
        );
        assert_eq!(
            blocks[1],
            Block::Bullet {
                indent: 0,
                text: "[下载 macOS Apple Silicon (aarch64) 安装包](https://github.com/kalicyh/clash-club-nsh/releases/download/v4.2.2/app.pkg)".into()
            }
        );
        assert_eq!(blocks[3], Block::Quote("提示：请先退出旧版。".into()));
        assert_eq!(blocks[4], Block::Code("echo ok".into()));
        assert_eq!(blocks[5], Block::Rule);

        let line2 = match &blocks[2] {
            Block::Bullet { text, .. } => parse_inlines(text),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            line2,
            vec![
                Inline::Link {
                    text: "下载 Arch 安装包".into(),
                    url: "https://github.com/kalicyh/clash-club-nsh/releases/download/v4.2.2/app.pkg.tar.zst".into()
                },
                Inline::Text("（".into()),
                Inline::Code("sudo pacman -U app.pkg.tar.zst".into()),
                Inline::Text("，含 ".into()),
                Inline::Bold("TUN".into()),
                Inline::Text(" 权限）".into()),
            ]
        );

        let para = match &blocks[6] {
            Block::Paragraph(text) => parse_inlines(text),
            other => panic!("unexpected {other:?}"),
        };
        assert!(
            !para.iter().any(
                |item| matches!(item, Inline::Link { url, .. } if url.starts_with("javascript:"))
            ),
            "unsafe scheme must not become a link: {para:?}"
        );
        assert!(para.contains(&Inline::Link {
            text: "https://example.com/a".into(),
            url: "https://example.com/a".into()
        }));
    }
}
