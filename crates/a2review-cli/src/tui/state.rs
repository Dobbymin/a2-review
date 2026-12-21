use std::collections::VecDeque;

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

pub(super) const MENU_UPDATE: usize = 7;
pub(super) const MENU: [&str; 8] = [
    "Foreground Watch",
    "Background Daemon",
    "One-shot Review",
    "Dry-run Check",
    "Daemon Stop",
    "저장소 관리",
    "GitHub 인증",
    "업데이트 (Update)",
];
const MAX_LINES: usize = 1000;
const MAX_CHARS: usize = 4096;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ActiveTab {
    #[default]
    Repos,
    Stream,
    Menu,
    Logs,
}

impl ActiveTab {
    pub(super) const ALL: [Self; 4] = [Self::Repos, Self::Stream, Self::Menu, Self::Logs];
    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }
    fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }
    fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
    /// Panes that scroll text rather than select an item.
    pub(super) fn scrolls(self) -> bool {
        matches!(self, Self::Stream | Self::Logs)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    None,
    Quit,
    Stop,
    ToggleMouse,
    Activate,
    ReloadLogs,
}

#[derive(Default)]
pub(super) struct HitAreas {
    pub tabs: [Rect; 4],
    pub list: Rect,
    pub list_rows: Rect,
    pub stream: Rect,
}

pub(super) struct State {
    pub tab: ActiveTab,
    pub show_help: bool,
    pub repos: Vec<(String, bool)>,
    pub account: String,
    pub daemon: String,
    pub heartbeat: String,
    pub mouse: bool,
    pub menu_index: usize,
    pub repo_index: usize,
    pub hits: HitAreas,
    pub lines: VecDeque<String>,
    pub scroll: usize,
    pub log_entries: Vec<String>,
    pub log_scroll: usize,
    pub logs_errors_only: bool,
    pub list_offset: usize,
    pub status: String,
    pub(super) follow_tail: bool,
    /// Rendered (wrapped) row counts and the visible height, from the last draw.
    pub(super) stream_rows: usize,
    pub(super) log_rows: usize,
    pub(super) viewport: usize,
    pub(super) list_viewport: usize,
    pub(super) wrap_width: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tab: ActiveTab::Repos,
            show_help: false,
            repos: Vec::new(),
            account: String::from("확인 중"),
            daemon: String::from("확인 중"),
            heartbeat: String::new(),
            mouse: true,
            menu_index: 0,
            repo_index: 0,
            hits: HitAreas::default(),
            lines: VecDeque::new(),
            scroll: 0,
            log_entries: Vec::new(),
            log_scroll: 0,
            logs_errors_only: true,
            list_offset: 0,
            status: String::new(),
            follow_tail: true,
            stream_rows: 0,
            log_rows: 0,
            viewport: 0,
            list_viewport: 0,
            wrap_width: 0,
        }
    }
}

// Capture strips escape sequences before they reach this UI. Independently
// forbid control characters in all other displayed strings (store/gh/config).
pub(super) fn clean(text: &str) -> String {
    crate::stream::sanitize_line(text).chars()
        .take(MAX_CHARS)
        .map(|c| match c {
            '\t' | '\n' | '\r' => ' ',
            c if c.is_control() || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') => '�',
            c => c,
        })
        .collect()
}

impl State {
    pub fn push_line(&mut self, text: &str) {
        if self.lines.len() == MAX_LINES
            && let Some(front) = self.lines.pop_front()
        {
            // Keep the rows the user is reading in place.
            let dropped = super::widgets::layout::wrap(&front, self.wrap_width)
                .len()
                .max(1);
            self.stream_rows = self.stream_rows.saturating_sub(dropped);
            if !self.follow_tail {
                self.scroll = self.scroll.saturating_sub(dropped);
            }
        }
        self.lines.push_back(clean(text));
        self.stream_rows += 1;
        self.clamp_scroll();
    }

    fn max_scroll(&self) -> usize {
        self.stream_rows.saturating_sub(self.viewport)
    }

    pub(super) fn clamp_scroll(&mut self) {
        self.scroll = if self.follow_tail {
            self.max_scroll()
        } else {
            self.scroll.min(self.max_scroll())
        };
    }

    fn max_log_scroll(&self) -> usize {
        self.log_rows.saturating_sub(self.viewport)
    }

    pub(super) fn clamp_log_scroll(&mut self) {
        self.log_scroll = self.log_scroll.min(self.max_log_scroll());
    }

    fn scroll_by(&mut self, delta: isize) {
        if self.tab == ActiveTab::Logs {
            self.log_scroll = self
                .log_scroll
                .saturating_add_signed(delta)
                .min(self.max_log_scroll());
            return;
        }
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.max_scroll());
        self.follow_tail = self.scroll == self.max_scroll();
    }

    fn scroll_to(&mut self, end: bool) {
        if self.tab == ActiveTab::Logs {
            self.log_scroll = if end { self.max_log_scroll() } else { 0 };
        } else {
            self.scroll = if end { self.max_scroll() } else { 0 };
            self.follow_tail = end;
        }
    }

    pub(super) fn list_selection(&mut self) -> (&mut usize, usize) {
        if self.tab == ActiveTab::Menu {
            (&mut self.menu_index, MENU.len())
        } else {
            (&mut self.repo_index, self.repos.len())
        }
    }

    fn list_move(&mut self, delta: isize) {
        let (selected, len) = self.list_selection();
        *selected = selected
            .saturating_add_signed(delta)
            .min(len.saturating_sub(1));
    }

    fn list_to(&mut self, end: bool) {
        let (selected, len) = self.list_selection();
        *selected = if end { len.saturating_sub(1) } else { 0 };
    }

    /// Move within the focused pane: select in a list, scroll in a text pane.
    fn move_by(&mut self, rows: isize) {
        if self.tab.scrolls() {
            self.scroll_by(rows);
        } else {
            self.list_move(rows);
        }
    }

    fn page(&self) -> isize {
        let rows = if self.tab.scrolls() {
            self.viewport
        } else {
            self.list_viewport
        };
        rows.saturating_sub(1).max(1) as isize
    }

    fn switch_tab(&mut self, tab: ActiveTab) -> Action {
        self.tab = tab;
        if tab == ActiveTab::Logs {
            Action::ReloadLogs
        } else {
            Action::None
        }
    }

    pub fn key(&mut self, event: KeyEvent) -> Action {
        if event.kind == KeyEventKind::Release {
            return Action::None;
        }
        let press = event.kind == KeyEventKind::Press;
        if event.modifiers.contains(KeyModifiers::CONTROL) {
            let half = (self.page() / 2).max(1);
            match event.code {
                KeyCode::Char('d') => self.move_by(half),
                KeyCode::Char('u') => self.move_by(-half),
                KeyCode::Char('c') => return Action::Stop,
                _ => {}
            }
            return Action::None;
        }
        if event
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            return Action::None;
        }
        if self.show_help {
            // The help box is modal: any key closes it, q still quits.
            if press {
                self.show_help = false;
            }
            return if event.code == KeyCode::Char('q') {
                Action::Quit
            } else {
                Action::None
            };
        }
        match event.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('?') if press => self.show_help = true,
            KeyCode::Right | KeyCode::Tab => return self.switch_tab(self.tab.next()),
            KeyCode::Left | KeyCode::BackTab => return self.switch_tab(self.tab.prev()),
            KeyCode::Char(c @ '1'..='4') => {
                return self.switch_tab(ActiveTab::ALL[usize::from(c as u8 - b'1')]);
            }
            KeyCode::Char('e') if self.tab == ActiveTab::Logs && press => {
                self.logs_errors_only = !self.logs_errors_only;
                self.log_scroll = 0;
                return Action::ReloadLogs;
            }
            KeyCode::Char('r') if self.tab == ActiveTab::Logs && press => {
                return Action::ReloadLogs;
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(self.page()),
            KeyCode::PageUp => self.move_by(-self.page()),
            KeyCode::Home | KeyCode::Char('g') if self.tab.scrolls() => self.scroll_to(false),
            KeyCode::End | KeyCode::Char('G') if self.tab.scrolls() => self.scroll_to(true),
            KeyCode::Home | KeyCode::Char('g') => self.list_to(false),
            KeyCode::End | KeyCode::Char('G') => self.list_to(true),
            KeyCode::Enter | KeyCode::Char(' ') if press && !self.tab.scrolls() => {
                return Action::Activate;
            }
            KeyCode::Esc | KeyCode::Char('s') => return Action::Stop,
            KeyCode::Char('m') if press => {
                self.mouse = !self.mouse;
                return Action::ToggleMouse;
            }
            _ => {}
        }
        Action::None
    }

    pub fn click(&mut self, event: MouseEvent) -> Action {
        if !self.mouse {
            return Action::None;
        }
        let pos = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(i) = self.hits.tabs.iter().position(|area| area.contains(pos)) {
                    return self.switch_tab(ActiveTab::ALL[i]);
                } else if self.hits.list.contains(pos) {
                    if self.tab == ActiveTab::Stream {
                        self.tab = ActiveTab::Repos;
                    }
                    if self.hits.list_rows.contains(pos) {
                        let row = self.list_offset + usize::from(event.row - self.hits.list_rows.y);
                        let (selected, len) = self.list_selection();
                        if row < len {
                            *selected = row;
                        }
                    }
                } else if self.hits.stream.contains(pos) {
                    self.tab = ActiveTab::Stream;
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let delta = if event.kind == MouseEventKind::ScrollUp {
                    -1
                } else {
                    1
                };
                if self.hits.list.contains(pos) {
                    self.list_move(delta);
                } else {
                    self.scroll_by(3 * delta);
                }
            }
            _ => {}
        }
        Action::None
    }
}
