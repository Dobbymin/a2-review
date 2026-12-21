use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

use super::banner;
use crate::tui::state::{ActiveTab, HitAreas, MENU, State, clean};

const SHORTCUTS: &str = "[Tab/1-4] 탭  [j/k] 이동  [Ctrl-d/u] 반페이지  [g/G] 맨위/끝  [m] 마우스  [Esc/s] 중단  [q] 종료";
const TAB_LABELS: [&str; 4] = ["1 Repos", "2 Stream", "3 Menu", "4 Logs"];

pub(in crate::tui) fn render(frame: &mut Frame<'_>, state: &mut State, color: bool) {
    let area = frame.area();
    let wide = area.width >= 76 && area.height >= 26;
    let [header, tabs, body, footer] = Layout::vertical([
        Constraint::Length(if wide { 8 } else { 3 }),
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(1),
    ])
    .areas(area);
    let [left, stream] =
        Layout::horizontal([Constraint::Percentage(32), Constraint::Percentage(68)]).areas(body);
    let styled = |fg, bold| {
        if color {
            let style = Style::default().fg(fg);
            if bold {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            }
        } else {
            Style::default()
        }
    };
    let highlight = styled(Color::Cyan, true);
    frame.render_widget(
        Paragraph::new(if wide { banner::WIDE } else { banner::COMPACT })
            .centered()
            .style(highlight)
            .block(Block::bordered()),
        header,
    );

    let tabs_block = Block::bordered().title("Views");
    let tabs_inner = tabs_block.inner(tabs);
    frame.render_widget(tabs_block, tabs);
    let mut x = tabs_inner.x;
    let mut tab_areas = [Rect::default(); 4];
    for (i, label) in TAB_LABELS.iter().enumerate() {
        let width = (label.len() as u16 + 3).min(tabs_inner.right().saturating_sub(x));
        let active = ActiveTab::ALL[i] == state.tab;
        let rect = Rect::new(x, tabs_inner.y, width, tabs_inner.height);
        tab_areas[i] = rect;
        frame.render_widget(
            Paragraph::new(if active {
                format!("[{label}]")
            } else {
                format!(" {label} ")
            })
            .style(if active { highlight } else { Style::default() }),
            rect,
        );
        x += width;
    }
    let indicators = if state.heartbeat.is_empty() {
        format!(
            "GitHub: {} · Daemon: {}",
            clean(&state.account),
            clean(&state.daemon)
        )
    } else {
        format!(
            "GitHub: {} · Daemon: {} · {}",
            clean(&state.account),
            clean(&state.daemon),
            clean(&state.heartbeat)
        )
    };
    frame.render_widget(
        Paragraph::new(indicators),
        Rect::new(
            x,
            tabs_inner.y,
            tabs_inner.right().saturating_sub(x),
            tabs_inner.height,
        ),
    );

    let menu = state.tab == ActiveTab::Menu;
    let left_block = Block::bordered().title(if menu { "Menu" } else { "Repos" });
    let list_rows = left_block.inner(left);
    let available = usize::from(list_rows.height);
    let (selected, len) = state.list_selection();
    *selected = (*selected).min(len.saturating_sub(1));
    let selected = *selected;
    let offset = state
        .list_offset
        .min(len.saturating_sub(available))
        .min(selected)
        .max((selected + 1).saturating_sub(available));
    state.list_offset = offset;
    let list = if len == 0 {
        vec![Line::raw("저장소 없음 · Menu에서 추가")]
    } else {
        (offset..len)
            .take(available)
            .map(|i| {
                let prefix = if i == selected { "> " } else { "  " };
                let text = if menu {
                    MENU[i].to_owned()
                } else {
                    let (repo, enabled) = &state.repos[i];
                    format!("[{}] {}", if *enabled { "on" } else { "off" }, clean(repo))
                };
                Line::from(Span::styled(
                    format!("{prefix}{text}"),
                    if i == selected {
                        highlight
                    } else {
                        Style::default()
                    },
                ))
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(list).block(left_block), left);
    state.hits = HitAreas {
        tabs: tab_areas,
        list: left,
        list_rows,
        stream,
    };
    state.clamp_scroll();
    if state.tab == ActiveTab::Logs {
        let mode = if state.logs_errors_only {
            "Errors"
        } else {
            "All"
        };
        let title = format!("Event Logs ({mode}) · [e] 필터 [r] 새로고침 *");
        let max_h = usize::from(stream.height.saturating_sub(2));
        let max_scroll = state.log_entries.len().saturating_sub(max_h);
        state.log_scroll = state.log_scroll.min(max_scroll);
        let visible = if state.log_entries.is_empty() {
            vec![Line::raw("기록된 이벤트가 없습니다.")]
        } else {
            state
                .log_entries
                .iter()
                .skip(state.log_scroll)
                .take(max_h)
                .map(|line| Line::raw(line.as_str()))
                .collect::<Vec<_>>()
        };
        frame.render_widget(
            Paragraph::new(visible).block(Block::bordered().title(title)),
            stream,
        );
    } else {
        let mut stream_title = String::from("Review Stream");
        if state.tab == ActiveTab::Stream {
            stream_title.push_str(" *");
        }
        let max_h = usize::from(stream.height.saturating_sub(2));
        let visible = if state.lines.is_empty() {
            vec![Line::raw(
                "대기 중 — 리뷰 감지 시에만 진행 내역을 표시합니다.",
            )]
        } else {
            state
                .lines
                .iter()
                .skip(state.scroll)
                .take(max_h)
                .map(|line| Line::raw(line.as_str()))
                .collect::<Vec<_>>()
        };
        frame.render_widget(
            Paragraph::new(visible).block(Block::bordered().title(stream_title)),
            stream,
        );
    }

    let footer_text = footer_text(&state.status, usize::from(footer.width));
    frame.render_widget(
        Paragraph::new(footer_text).style(styled(Color::Gray, false)),
        footer,
    );
}

fn footer_text(status: &str, width: usize) -> String {
    const HINTS: [&str; 3] = [
        SHORTCUTS,
        "[Tab/1-4] [j/k] [Ctrl-d/u] [g/G] [m] [Esc/s] [q]",
        "[q] 종료",
    ];
    let status = clean(status);
    let fit = |remaining| {
        HINTS
            .iter()
            .copied()
            .find(|hint| Line::raw(*hint).width() <= remaining)
    };
    if status.is_empty() {
        return fit(width).unwrap_or(HINTS[2]).to_owned();
    }
    const SEP: &str = "  ·  ";
    let remaining =
        width.saturating_sub(Line::raw(status.as_str()).width() + Line::raw(SEP).width());
    match fit(remaining) {
        Some(hint) => format!("{status}{SEP}{hint}"),
        None => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn footer_prioritizes_status_and_keeps_shortcuts_when_they_fit() {
        let status = "인증 상태를 확인할 수 없습니다.";
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut state = State::default();
        state.status = status.into();
        terminal
            .draw(|frame| render(frame, &mut state, false))
            .unwrap();
        let footer: String = terminal.backend().buffer().content[2900..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(footer.starts_with("인 증"), "{footer}");
        assert!(footer.contains("[q]"), "{footer}");
        assert_eq!(footer_text(status, 20), status);
        assert!(footer_text("", 100).starts_with("[Tab/1-4]"));
    }

    #[test]
    fn banner_switches_at_both_thresholds_and_no_color_has_no_styles() {
        for (w, h, wide) in [
            (76, 26, true),
            (75, 26, false),
            (76, 25, false),
            (1, 1, false),
        ] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut state = State::default();
            terminal
                .draw(|frame| render(frame, &mut state, false))
                .unwrap();
            let cells = &terminal.backend().buffer().content;
            let screen: String = cells.iter().map(|c| c.symbol()).collect();
            assert_eq!(screen.contains("█████"), wide);
            if w > 1 {
                assert_eq!(screen.contains("A2 REVIEW · TUI"), !wide);
            }
            assert!(cells.iter().all(|cell| cell.fg == Color::Reset
                && cell.bg == Color::Reset
                && cell.modifier.is_empty()));
        }
    }

    #[test]
    fn hit_areas_select_scrolled_rows_and_stream_scrollback_is_bounded() {
        let mut terminal = Terminal::new(TestBackend::new(76, 26)).unwrap();
        let mut state = State::default();
        state.repos = (0..50).map(|i| (format!("demo/r{i}"), true)).collect();
        for i in 0..1050 {
            state.push_line(&format!("line {i}\x1b\u{009b}"));
        }
        terminal
            .draw(|frame| render(frame, &mut state, true))
            .unwrap();
        assert_eq!(state.lines.len(), 1000);
        assert_eq!(state.lines[0], "line 50");
        assert_eq!(
            state.scroll,
            1000 - usize::from(state.hits.stream.height - 2)
        );
        let tail = state.scroll;
        let press = |code| KeyEvent::new(code, KeyModifiers::NONE);
        state.key(press(KeyCode::Char('2')));
        state.key(press(KeyCode::Char('k')));
        assert_eq!(state.scroll, tail - 3);
        state.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(state.scroll, tail - 15);
        state.key(press(KeyCode::Char('g')));
        assert_eq!(state.scroll, 0);
        state.key(press(KeyCode::Char('G')));
        assert_eq!(state.scroll, tail);
        state.key(press(KeyCode::Tab));
        assert_eq!(state.tab, ActiveTab::Menu);
        state.key(press(KeyCode::Tab));
        assert_eq!(state.tab, ActiveTab::Logs);
        state.key(press(KeyCode::Tab));
        assert_eq!(state.tab, ActiveTab::Repos);
        for _ in 0..20 {
            state.key(press(KeyCode::Down));
        }
        terminal
            .draw(|frame| render(frame, &mut state, true))
            .unwrap();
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
        state.key(press(KeyCode::Char('m')));
        state.click(click_at(state.hits.stream));
        assert_eq!(state.tab, ActiveTab::Menu);
    }
}
