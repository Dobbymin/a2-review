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
    fn next(self) -> Self {
        match self {
            Self::Repos => Self::Stream,
            Self::Stream => Self::Menu,
            Self::Menu => Self::Logs,
            Self::Logs => Self::Repos,
        }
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
    follow_tail: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            tab: ActiveTab::Repos,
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
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
            if !self.follow_tail {
                self.scroll = self.scroll.saturating_sub(1);
            }
        }
        self.lines.push_back(clean(text));
        self.clamp_scroll();
    }

    fn max_scroll(&self) -> usize {
        self.lines
            .len()
            .saturating_sub(usize::from(self.hits.stream.height.saturating_sub(2)))
    }

    pub(super) fn clamp_scroll(&mut self) {
        self.scroll = if self.follow_tail {
            self.max_scroll()
        } else {
            self.scroll.min(self.max_scroll())
        };
    }

    fn max_log_scroll(&self) -> usize {
        self.log_entries
            .len()
            .saturating_sub(usize::from(self.hits.stream.height.saturating_sub(2)))
    }

    fn scroll_logs_by(&mut self, delta: isize) {
        self.log_scroll = self
            .log_scroll
            .saturating_add_signed(delta)
            .min(self.max_log_scroll());
    }

    fn scroll_by(&mut self, delta: isize) {
        if self.tab == ActiveTab::Logs {
            self.scroll_logs_by(delta);
            return;
        }
        self.scroll = self
            .scroll
            .saturating_add_signed(delta)
            .min(self.max_scroll());
        self.follow_tail = self.scroll == self.max_scroll();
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

    pub fn key(&mut self, event: KeyEvent) -> Action {
        if event.kind == KeyEventKind::Release {
            return Action::None;
        }
        if event.modifiers.contains(KeyModifiers::CONTROL) {
            match event.code {
                KeyCode::Char('d') => self.scroll_by(12),
                KeyCode::Char('u') => self.scroll_by(-12),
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
        match event.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Tab => self.tab = self.tab.next(),
            KeyCode::Char('1') => self.tab = ActiveTab::Repos,
            KeyCode::Char('2') => self.tab = ActiveTab::Stream,
            KeyCode::Char('3') => self.tab = ActiveTab::Menu,
            KeyCode::Char('4') => {
                self.tab = ActiveTab::Logs;
                return Action::ReloadLogs;
            }
            KeyCode::Char('e')
                if self.tab == ActiveTab::Logs && event.kind == KeyEventKind::Press =>
            {
                self.logs_errors_only = !self.logs_errors_only;
                self.log_scroll = 0;
                return Action::ReloadLogs;
            }
            KeyCode::Char('r')
                if self.tab == ActiveTab::Logs && event.kind == KeyEventKind::Press =>
            {
                return Action::ReloadLogs;
            }
            KeyCode::Char('j') | KeyCode::Down
                if matches!(self.tab, ActiveTab::Stream | ActiveTab::Logs) =>
            {
                self.scroll_by(3)
            }
            KeyCode::Char('k') | KeyCode::Up
                if matches!(self.tab, ActiveTab::Stream | ActiveTab::Logs) =>
            {
                self.scroll_by(-3)
            }
            KeyCode::Char('j') | KeyCode::Down => self.list_move(1),
            KeyCode::Char('k') | KeyCode::Up => self.list_move(-1),
            KeyCode::Char('g') if self.tab == ActiveTab::Logs => {
                self.log_scroll = 0;
            }
            KeyCode::Char('G') if self.tab == ActiveTab::Logs => {
                self.log_scroll = self.max_log_scroll();
            }
            KeyCode::Char('g') => {
                self.scroll = 0;
                self.follow_tail = false;
            }
            KeyCode::Char('G') => {
                self.scroll = self.max_scroll();
                self.follow_tail = true;
            }
            KeyCode::Enter | KeyCode::Char(' ')
                if event.kind == KeyEventKind::Press
                    && !matches!(self.tab, ActiveTab::Stream | ActiveTab::Logs) =>
            {
                return Action::Activate;
            }
            KeyCode::Esc | KeyCode::Char('s') => return Action::Stop,
            KeyCode::Char('m') if event.kind == KeyEventKind::Press => {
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
                    self.tab = ActiveTab::ALL[i];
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
