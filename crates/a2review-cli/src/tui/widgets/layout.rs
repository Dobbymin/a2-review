use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use unicode_width::UnicodeWidthChar;

use super::banner;
use crate::tui::state::{ActiveTab, HitAreas, MENU, State, clean};

/// Both panes side by side from this width; below it only the focused pane.
pub(in crate::tui) const SPLIT_MIN_WIDTH: u16 = 80;
/// The large banner only when it leaves the panes enough room.
pub(in crate::tui) const BANNER_MIN_WIDTH: u16 = 72;
pub(in crate::tui) const BANNER_MIN_HEIGHT: u16 = 32;

const TAB_NAMES: [&str; 4] = ["Repos", "Stream", "Menu", "Logs"];
const HINTS: [&str; 3] = [
    "←/→ 화면  ↑/↓ 이동  Enter 실행  PgUp/PgDn 페이지  Home/End 처음·끝  Esc 중단  ? 도움말  q 종료",
    "←/→ 화면  ↑/↓ 이동  Enter 실행  Esc 중단  ? 도움말  q 종료",
    "? 도움말  q 종료",
];
const HELP: [(&str, &str); 13] = [
    ("← / →", "화면 바꾸기 (Repos · Stream · Menu · Logs)"),
    ("Tab / 1-4", "화면 바꾸기"),
    ("↑ / ↓", "항목 이동, 스트림·로그는 한 줄 스크롤"),
    ("PgUp / PgDn", "한 페이지 이동"),
    ("Home / End", "처음 / 끝 (End는 최신 줄 따라가기)"),
    ("Enter / Space", "Repos: 켜기·끄기  Menu: 실행"),
    ("Esc / s", "실행 중인 작업 중단"),
    ("e / r", "Logs: 오류만·전체 전환 / 새로고침"),
    ("m", "마우스 켜기·끄기 (끄면 텍스트 복사 가능)"),
    ("?", "이 도움말 열기·닫기"),
    ("q", "종료"),
    ("j / k, g / G", "↑ / ↓, Home / End와 같음"),
    ("Ctrl-d / Ctrl-u", "반 페이지 이동"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::tui) struct Plan {
    pub banner: bool,
    pub split: bool,
}

impl Plan {
    pub(in crate::tui) fn for_size(width: u16, height: u16) -> Self {
        Self {
            banner: width >= BANNER_MIN_WIDTH && height >= BANNER_MIN_HEIGHT,
            split: width >= SPLIT_MIN_WIDTH,
        }
    }
}

struct Styles {
    color: bool,
}

impl Styles {
    fn fg(&self, fg: Color) -> Style {
        if self.color {
            Style::default().fg(fg)
        } else {
            Style::default()
        }
    }
    fn highlight(&self) -> Style {
        if self.color {
            self.fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    }
    fn active_tab(&self) -> Style {
        if self.color {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        }
    }
    fn muted(&self) -> Style {
        self.fg(Color::Gray)
    }
    fn border(&self, focused: bool) -> Style {
        if focused {
            self.fg(Color::Cyan)
        } else {
            Style::default()
        }
    }
}

pub(in crate::tui) fn render(frame: &mut Frame<'_>, state: &mut State, color: bool) {
    let area = frame.area();
    let plan = Plan::for_size(area.width, area.height);
    let styles = Styles { color };
    let [header, views, body, footer] = Layout::vertical([
        Constraint::Length(if plan.banner { 8 } else { 0 }),
        Constraint::Length(2),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);
    if plan.banner {
        frame.render_widget(
            Paragraph::new(banner::WIDE)
                .centered()
                .style(styles.highlight())
                .block(Block::bordered()),
            header,
        );
    }

    let tabs = render_views(frame, state, &styles, views, !plan.banner);

    let (left, stream) = if plan.split {
        let left_width = (body.width * 3 / 10).clamp(26, 40);
        let [left, stream] =
            Layout::horizontal([Constraint::Length(left_width), Constraint::Min(0)]).areas(body);
        (left, stream)
    } else if state.tab.scrolls() {
        (Rect::default(), body)
    } else {
        (body, Rect::default())
    };

    let list_rows = render_list(frame, state, &styles, left);
    state.hits = HitAreas {
        tabs,
        list: left,
        list_rows,
        stream,
    };
    render_text_pane(frame, state, &styles, stream);

    frame.render_widget(
        Paragraph::new(footer_text(&state.status, usize::from(footer.width))).style(styles.muted()),
        footer,
    );

    if state.show_help {
        render_help(frame, &styles, area);
    }
}

/// Two lines, no border: the view switcher, then a short status line.
fn render_views(
    frame: &mut Frame<'_>,
    state: &State,
    styles: &Styles,
    area: Rect,
    title: bool,
) -> [Rect; 4] {
    let mut tab_areas = [Rect::default(); 4];
    if area.height == 0 {
        return tab_areas;
    }
    let width = usize::from(area.width);
    let numbered = width >= 44;
    let labels: Vec<String> = TAB_NAMES
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if numbered {
                format!(" {} {name} ", i + 1)
            } else {
                format!(" {name} ")
            }
        })
        .collect();
    let tabs_width: usize = labels.iter().map(|l| text_width(l) + 1).sum();
    let title_text = format!(" {} ", banner::TITLE);
    let show_title = title && width >= tabs_width + text_width(&title_text) + 2;

    let mut spans = Vec::new();
    let mut x = area.x;
    if show_title {
        spans.push(Span::styled(title_text.clone(), styles.highlight()));
        spans.push(Span::raw("│"));
        x += (text_width(&title_text) + 1) as u16;
    }
    for (i, label) in labels.iter().enumerate() {
        let active = ActiveTab::ALL[i] == state.tab;
        let shown = if active && !styles.color {
            format!("[{}]", label.trim())
        } else {
            label.clone()
        };
        let w = text_width(&shown) as u16;
        let visible = w.min(area.right().saturating_sub(x));
        tab_areas[i] = Rect::new(x, area.y, visible, 1);
        spans.push(Span::styled(
            shown,
            if active {
                styles.active_tab()
            } else {
                Style::default()
            },
        ));
        spans.push(Span::raw(" "));
        x = x.saturating_add(w + 1);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if area.height > 1 {
        frame.render_widget(
            Paragraph::new(status_line(state, width)).style(styles.muted()),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
    }
    tab_areas
}

/// Only what tells the user whether reviews can run: account, daemon, last poll.
pub(in crate::tui) fn status_line(state: &State, width: usize) -> String {
    let account = clean(&state.account);
    let account = account
        .split_once(" (")
        .map_or(account.as_str(), |(head, _)| head);
    let mut parts = vec![
        format!("GitHub {account}"),
        format!("데몬 {}", short_daemon(&state.daemon)),
    ];
    if !state.heartbeat.is_empty() {
        parts.push(clean(&state.heartbeat));
    }
    // Drop the least important part first, then truncate.
    while parts.len() > 2 && text_width(&format!(" {}", parts.join(" · "))) > width {
        parts.pop();
    }
    truncate(&format!(" {}", parts.join(" · ")), width)
}

pub(in crate::tui) fn short_daemon(raw: &str) -> String {
    let raw = clean(raw);
    let low = raw.to_lowercase();
    if low.starts_with("not loaded") || low.contains("/ inactive") || low.contains("/ failed") {
        "꺼짐".into()
    } else if low.starts_with("loaded") || low.contains("/ active") {
        "켜짐".into()
    } else if low.contains("not-found") {
        "설치 안 됨".into()
    } else if raw.starts_with("확인 실패") {
        // The full error stays in the Logs view; one line has no room for it.
        "확인 실패".into()
    } else if low == "unsupported os" {
        "지원 안 됨".into()
    } else {
        raw
    }
}

fn render_list(frame: &mut Frame<'_>, state: &mut State, styles: &Styles, area: Rect) -> Rect {
    if area.is_empty() {
        state.list_viewport = 0;
        return Rect::default();
    }
    let menu = state.tab == ActiveTab::Menu;
    let focused = !state.tab.scrolls();
    let block = Block::bordered()
        .title(if menu { " Menu " } else { " Repos " })
        .border_style(styles.border(focused));
    let rows = block.inner(area);
    let available = usize::from(rows.height);
    state.list_viewport = available;
    let (selected, len) = state.list_selection();
    *selected = (*selected).min(len.saturating_sub(1));
    let selected = *selected;
    let offset = state
        .list_offset
        .min(len.saturating_sub(available))
        .min(selected)
        .max((selected + 1).saturating_sub(available));
    state.list_offset = offset;
    let row_width = usize::from(rows.width);
    let lines = if len == 0 {
        vec![Line::raw(truncate(
            "저장소 없음 · Menu에서 추가",
            row_width,
        ))]
    } else {
        (offset..len)
            .take(available)
            .map(|i| {
                let prefix = if i == selected { "› " } else { "  " };
                let text = if menu {
                    MENU[i].to_owned()
                } else {
                    let (repo, enabled) = &state.repos[i];
                    format!("{} {}", if *enabled { "●" } else { "○" }, clean(repo))
                };
                Line::from(Span::styled(
                    truncate(&format!("{prefix}{text}"), row_width),
                    if i == selected {
                        styles.highlight()
                    } else {
                        Style::default()
                    },
                ))
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).block(block), area);
    rows
}

fn render_text_pane(frame: &mut Frame<'_>, state: &mut State, styles: &Styles, area: Rect) {
    if area.is_empty() {
        state.viewport = 0;
        return;
    }
    let logs = state.tab == ActiveTab::Logs;
    let focused = state.tab.scrolls();
    let inner = Block::bordered().inner(area);
    let width = usize::from(inner.width);
    state.viewport = usize::from(inner.height);
    state.wrap_width = width;
    let source: Vec<&str> = if logs {
        state.log_entries.iter().map(String::as_str).collect()
    } else {
        state.lines.iter().map(String::as_str).collect()
    };
    let rows: Vec<String> = source.iter().flat_map(|line| wrap(line, width)).collect();
    let (offset, at_end) = if logs {
        state.log_rows = rows.len();
        state.clamp_log_scroll();
        (
            state.log_scroll,
            state.log_scroll + state.viewport >= rows.len(),
        )
    } else {
        state.stream_rows = rows.len();
        state.clamp_scroll();
        (state.scroll, state.scroll + state.viewport >= rows.len())
    };
    let mut title = if logs {
        let mode = if state.logs_errors_only {
            "오류만"
        } else {
            "전체"
        };
        format!(" Event Logs · {mode} ")
    } else {
        String::from(" Review Stream ")
    };
    if !at_end {
        title.push_str("· ↓ 더 있음 (End) ");
    }
    if focused && !styles.color {
        title.push_str("* ");
    }
    let visible: Vec<Line> = if rows.is_empty() {
        let empty = if logs {
            "기록된 이벤트가 없습니다."
        } else {
            "대기 중 — 리뷰를 감지하면 진행 내역이 여기에 나옵니다."
        };
        wrap(empty, width).into_iter().map(Line::raw).collect()
    } else {
        rows.into_iter()
            .skip(offset)
            .take(state.viewport)
            .map(Line::raw)
            .collect()
    };
    let block = Block::bordered()
        .title(truncate(&title, usize::from(area.width.saturating_sub(2))))
        .border_style(styles.border(focused));
    frame.render_widget(Paragraph::new(visible).block(block), area);
}

fn render_help(frame: &mut Frame<'_>, styles: &Styles, area: Rect) {
    let key_width = HELP.iter().map(|(k, _)| text_width(k)).max().unwrap_or(0);
    let lines: Vec<String> = HELP
        .iter()
        .map(|(k, v)| format!("{k}{}  {v}", " ".repeat(key_width - text_width(k))))
        .collect();
    let content_width = lines.iter().map(|l| text_width(l)).max().unwrap_or(0);
    let width = (content_width as u16 + 4).min(area.width);
    let height = (lines.len() as u16 + 2).min(area.height);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner_width = usize::from(width.saturating_sub(4));
    frame.render_widget(Clear, rect);
    frame.render_widget(
        Paragraph::new(
            lines
                .iter()
                .map(|l| Line::raw(format!(" {}", truncate(l, inner_width))))
                .collect::<Vec<_>>(),
        )
        .block(
            Block::bordered()
                .title(truncate(
                    " 키보드 도움말 · 아무 키나 누르면 닫힘 ",
                    usize::from(width.saturating_sub(2)),
                ))
                .border_style(styles.border(true)),
        ),
        rect,
    );
}

fn footer_text(status: &str, width: usize) -> String {
    let status = clean(status);
    let fit = |remaining| {
        HINTS
            .iter()
            .copied()
            .find(|hint| text_width(hint) <= remaining)
    };
    if status.is_empty() {
        return truncate(fit(width).unwrap_or(HINTS[2]), width);
    }
    const SEP: &str = "  ·  ";
    let remaining = width.saturating_sub(text_width(&status) + text_width(SEP));
    match fit(remaining) {
        Some(hint) => format!("{status}{SEP}{hint}"),
        None => truncate(&status, width),
    }
}

fn text_width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Cut to `width` display columns, ending with `…` when something was cut.
pub(in crate::tui) fn truncate(text: &str, width: usize) -> String {
    if text_width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        out.push(c);
        used += w;
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// Wrap to `width` display columns, preferring spaces; continuation rows are
/// indented so one entry still reads as one entry.
pub(in crate::tui) fn wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let indent = if width > 20 { "  " } else { "" };
    let indent_width = text_width(indent);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    // Byte index in `row` just after the last space.
    let mut space: Option<usize> = None;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width && !row.trim().is_empty() {
            if c == ' ' {
                // Break on the space itself and drop it.
                rows.push(row.trim_end().to_owned());
                row = indent.to_owned();
                used = indent_width;
                space = None;
                continue;
            }
            // Carry the last word over only if it fits on the next row.
            let carry = space.filter(|&at| {
                at < row.len()
                    && text_width(&row[..at]) > indent_width
                    && indent_width + text_width(&row[at..]) + w <= width
            });
            let rest = carry.map(|at| row.split_off(at)).unwrap_or_default();
            rows.push(row.trim_end().to_owned());
            row = format!("{indent}{rest}");
            used = text_width(&row);
            space = None;
        }
        row.push(c);
        used += w;
        if c == ' ' {
            space = Some(row.len());
        }
    }
    rows.push(row);
    rows
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::tui::state::Action;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    fn draw(state: &mut State, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| render(frame, state, true)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn press(state: &mut State, code: KeyCode) -> Action {
        state.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn footer_prioritizes_status_and_keeps_shortcuts_when_they_fit() {
        let status = "인증 상태를 확인할 수 없습니다.";
        let mut state = State::default();
        state.status = status.into();
        let screen = draw(&mut state, 100, 30);
        let footer = screen.last().unwrap().replace(' ', "");
        assert!(footer.starts_with("인증상태"), "{footer}");
        assert!(footer.contains("q종료"), "{footer}");
        let cut = footer_text(status, 20);
        assert!(cut.ends_with('…') && text_width(&cut) <= 20, "{cut}");
        assert!(footer_text("", 200).starts_with("←/→ 화면"));
        assert_eq!(footer_text("", 40), "? 도움말  q 종료");
    }

    #[test]
    fn banner_only_when_there_is_room_and_no_color_has_no_styles() {
        for (w, h, wide) in [
            (100, 32, true),
            (72, 32, true),
            (71, 40, false),
            (120, 31, false),
            (1, 1, false),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut state = State::default();
            terminal
                .draw(|frame| render(frame, &mut state, false))
                .unwrap();
            let cells = &terminal.backend().buffer().content;
            let screen: String = cells.iter().map(|c| c.symbol()).collect();
            assert_eq!(screen.contains("█████"), wide, "{w}x{h}");
            assert!(cells.iter().all(|cell| cell.fg == Color::Reset
                && cell.bg == Color::Reset
                && cell.modifier.is_empty()));
        }
    }

    #[test]
    fn views_take_two_lines_and_status_is_short() {
        let mut state = State::default();
        state.account = "@dobbymin".into();
        state.daemon = "loaded (io.a2review.daemon)".into();
        state.heartbeat = "마지막 점검 21:40 · 열린 PR 3".into();
        let screen = draw(&mut state, 100, 24);
        assert!(screen[0].contains("A2 REVIEW"), "{}", screen[0]);
        assert!(screen[0].contains("1 Repos") && screen[0].contains("4 Logs"));
        assert_eq!(
            screen[1].replace(' ', ""),
            "GitHub@dobbymin·데몬켜짐·마지막점검21:40·열린PR3"
        );
        assert!(!screen.iter().any(|l| l.contains("io.a2review.daemon")));
        // The panes start right below the two view lines.
        assert!(screen[2].starts_with('┌'), "{}", screen[2]);
        // On a narrow terminal the least important part goes first.
        assert_eq!(status_line(&state, 32), " GitHub @dobbymin · 데몬 켜짐");
        assert_eq!(short_daemon("not loaded (io.a2review.daemon)"), "꺼짐");
        assert_eq!(short_daemon("loaded / active (a2review.timer)"), "켜짐");
        assert_eq!(short_daemon("loaded / inactive (a2review.timer)"), "꺼짐");
        assert_eq!(
            short_daemon("확인 실패: daemon error: systemctl show a2review.timer: Failed"),
            "확인 실패"
        );
    }

    #[test]
    fn long_stream_lines_wrap_instead_of_being_cut() {
        let mut state = State::default();
        state.tab = ActiveTab::Stream;
        let long = "Reviewing Dobbymin/a2-review#21@930c713 via codex-cli (gpt-5-codex) — 리뷰 결과를 게시했습니다 END";
        state.push_line(long);
        for (w, h) in [(120, 30), (80, 24), (60, 20), (40, 12)] {
            let screen = draw(&mut state, w, h);
            let text: String = screen.iter().map(|l| l.replace(['│', ' '], "")).collect();
            assert!(text.contains("END"), "{w}x{h}\n{}", screen.join("\n"));
            assert!(text.contains("게시했습니다"), "{w}x{h}");
        }
        assert_eq!(wrap("aaaa bbbb cccc", 9), vec!["aaaa bbbb", "cccc"]);
        assert_eq!(wrap("가나다라", 4), vec!["가나", "다라"]);
        assert!(wrap("x", 0).is_empty());
        // Wide characters never push a row past the width.
        for width in 21..40 {
            let text = format!("é x {}", "나".repeat(19));
            for row in wrap(&text, width) {
                assert!(text_width(&row) <= width, "{width}: {row:?}");
            }
        }
    }

    #[test]
    fn dropping_a_wrapped_old_line_keeps_the_view_in_place() {
        let mut state = State::default();
        state.tab = ActiveTab::Stream;
        for i in 0..1000 {
            state.push_line(&format!("{i:04} {}", "x".repeat(120)));
        }
        draw(&mut state, 100, 26);
        let rows_per_line = state.stream_rows / 1000;
        assert!(rows_per_line >= 2);
        press(&mut state, KeyCode::PageUp);
        let held = state.scroll;
        state.push_line("new");
        draw(&mut state, 100, 26);
        assert_eq!(state.scroll, held - rows_per_line);
    }

    #[test]
    fn narrow_terminal_shows_only_the_focused_pane() {
        let mut state = State::default();
        state.repos = vec![("demo/one".into(), true)];
        state.push_line("stream line");
        let screen = draw(&mut state, 60, 20).join("\n");
        assert!(screen.contains("Repos") && screen.contains("demo/one"));
        assert!(!screen.contains("stream line"));
        press(&mut state, KeyCode::Right);
        let screen = draw(&mut state, 60, 20).join("\n");
        assert!(screen.contains("stream line"));
        assert!(!screen.contains("demo/one"));
        // Wide terminals show both.
        let screen = draw(&mut state, 100, 20).join("\n");
        assert!(screen.contains("stream line") && screen.contains("demo/one"));
        // Tiny terminals still draw without panicking.
        state.show_help = true;
        for (w, h) in [(1, 1), (10, 3), (20, 4), (80, 5)] {
            draw(&mut state, w, h);
        }
    }

    #[test]
    fn arrow_keys_reach_every_view_and_action() {
        let mut state = State::default();
        state.repos = (0..5).map(|i| (format!("demo/r{i}"), true)).collect();
        draw(&mut state, 100, 30);
        assert_eq!(state.tab, ActiveTab::Repos);
        press(&mut state, KeyCode::Down);
        press(&mut state, KeyCode::Down);
        assert_eq!(state.repo_index, 2);
        assert_eq!(press(&mut state, KeyCode::Enter), Action::Activate);
        press(&mut state, KeyCode::End);
        assert_eq!(state.repo_index, 4);
        press(&mut state, KeyCode::Home);
        assert_eq!(state.repo_index, 0);
        press(&mut state, KeyCode::Right);
        assert_eq!(state.tab, ActiveTab::Stream);
        assert_eq!(press(&mut state, KeyCode::Enter), Action::None);
        press(&mut state, KeyCode::Right);
        assert_eq!(state.tab, ActiveTab::Menu);
        press(&mut state, KeyCode::Down);
        assert_eq!(state.menu_index, 1);
        assert_eq!(press(&mut state, KeyCode::Enter), Action::Activate);
        assert_eq!(press(&mut state, KeyCode::Right), Action::ReloadLogs);
        assert_eq!(state.tab, ActiveTab::Logs);
        press(&mut state, KeyCode::Right);
        assert_eq!(state.tab, ActiveTab::Repos);
        press(&mut state, KeyCode::Left);
        assert_eq!(state.tab, ActiveTab::Logs);
        assert_eq!(press(&mut state, KeyCode::Esc), Action::Stop);
        // Help is modal and lists the arrow keys.
        press(&mut state, KeyCode::Char('?'));
        let screen = draw(&mut state, 100, 30).join("\n").replace(' ', "");
        assert!(screen.contains("키보드도움말") && screen.contains("PgUp/PgDn"));
        press(&mut state, KeyCode::Right);
        assert!(!state.show_help);
        assert_eq!(state.tab, ActiveTab::Logs);
    }

    #[test]
    fn hit_areas_select_scrolled_rows_and_stream_scrollback_is_bounded() {
        let mut state = State::default();
        state.repos = (0..50).map(|i| (format!("demo/r{i}"), true)).collect();
        for i in 0..1050 {
            state.push_line(&format!("line {i}\x1b\u{009b}"));
        }
        draw(&mut state, 100, 26);
        assert_eq!(state.lines.len(), 1000);
        assert_eq!(state.lines[0], "line 50");
        let viewport = usize::from(state.hits.stream.height - 2);
        assert_eq!(state.viewport, viewport);
        assert_eq!(state.scroll, 1000 - viewport);
        let tail = state.scroll;
        press(&mut state, KeyCode::Char('2'));
        press(&mut state, KeyCode::Up);
        assert_eq!(state.scroll, tail - 1);
        press(&mut state, KeyCode::Char('k'));
        assert_eq!(state.scroll, tail - 2);
        press(&mut state, KeyCode::PageUp);
        assert_eq!(state.scroll, tail - 2 - (viewport - 1));
        let screen = draw(&mut state, 100, 26).join("\n").replace(' ', "");
        assert!(screen.contains("더있음"), "{screen}");
        // New lines do not move the view while the user reads older ones.
        let held = state.scroll;
        state.push_line("new");
        draw(&mut state, 100, 26);
        assert_eq!(state.scroll, held - 1);
        press(&mut state, KeyCode::Home);
        assert_eq!(state.scroll, 0);
        press(&mut state, KeyCode::End);
        draw(&mut state, 100, 26);
        assert_eq!(state.scroll, 1000 - viewport);
        state.push_line("newest");
        draw(&mut state, 100, 26);
        assert_eq!(state.scroll, 1000 - viewport, "End follows new lines");
        state.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(state.scroll < 1000 - viewport);
        press(&mut state, KeyCode::Tab);
        assert_eq!(state.tab, ActiveTab::Menu);
        press(&mut state, KeyCode::Tab);
        assert_eq!(state.tab, ActiveTab::Logs);
        press(&mut state, KeyCode::Tab);
        assert_eq!(state.tab, ActiveTab::Repos);
        for _ in 0..30 {
            press(&mut state, KeyCode::Down);
        }
        draw(&mut state, 100, 26);
        assert!(state.list_offset > 0);
        let click_at = |r: Rect| MouseEvent {
            column: r.x,
            row: r.y,
            kind: MouseEventKind::Down(MouseButton::Left),
            modifiers: KeyModifiers::NONE,
        };
        state.click(click_at(state.hits.list_rows));
        assert_eq!(state.repo_index, state.list_offset);
        state.click(click_at(state.hits.stream));
        assert_eq!(state.tab, ActiveTab::Stream);
        state.click(click_at(state.hits.tabs[2]));
        assert_eq!(state.tab, ActiveTab::Menu);
        press(&mut state, KeyCode::Char('m'));
        state.click(click_at(state.hits.stream));
        assert_eq!(state.tab, ActiveTab::Menu);
    }
}
