use std::collections::{HashMap, VecDeque};

use a2review_core::{doctor::CheckSeverity, events::EventEntry};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};

use super::prs::{Card, Group};

pub(super) const MENU_REPOS: usize = 0;
pub(super) const MENU_AUTH: usize = 1;
pub(super) const MENU_UPDATE: usize = 2;
pub(super) const MENU: [&str; 3] = ["저장소 추가·관리", "GitHub 계정", "업데이트"];
const MAX_LINES: usize = 1000;
const MAX_CHARS: usize = 4096;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum View {
    /// PR list; the selected PR beside it when there is room.
    #[default]
    Board,
    /// The selected PR has the focus and scrolls.
    Detail,
    Logs,
    /// Settings: accounts, updates, repository switches and reviewer status.
    Menu,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Reviewer {
    pub id: String,
    pub model: String,
    pub family: String,
    pub enabled: bool,
}

/// A question that must be answered before something starts or stops.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Confirm {
    /// The PR is fixed here; the selection may change while this is open.
    Review {
        repo: String,
        number: u64,
        title: String,
        reviewers: Vec<String>,
        retry: bool,
    },
    AutoOn {
        repos: usize,
        interval: String,
    },
    AutoOff,
    /// The PR reviewed here, as `owner/repo#1`.
    Stop(String),
    Quit(String),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum LogMode {
    #[default]
    All,
    Errors,
    /// Output of the job started from this dashboard.
    Output,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    None,
    Quit,
    Stop,
    ToggleMouse,
    Activate,
    Refresh,
    OpenPr,
    /// Enter on a PR.
    Primary,
    AutoReview,
    /// The open question was answered with yes / with a preview.
    Accept,
    Preview,
}

#[derive(Default)]
pub(super) struct HitAreas {
    pub list: Rect,
    pub list_rows: Rect,
    /// Selectable item on each visible list row; section titles have none.
    pub items: Vec<Option<usize>>,
    pub detail: Rect,
}

pub(super) struct State {
    pub view: View,
    pub log_mode: LogMode,
    pub show_help: bool,
    pub confirm: Option<Confirm>,
    pub cards: Vec<Card>,
    pub card_index: usize,
    /// The user chose a PR; until then the most urgent one stays selected.
    chosen: bool,
    pub repos: Vec<(String, bool)>,
    pub reviewers: Vec<Reviewer>,
    /// Severity and detail per reviewer id, read when the settings open.
    pub reviewer_checks: HashMap<String, (CheckSeverity, String)>,
    pub checking_reviewers: bool,
    /// List title and warning, derived from the last refresh.
    pub refreshing: bool,
    pub updated: String,
    pub warning: String,
    pub refresh_failed: bool,
    pub account: String,
    pub daemon: String,
    pub heartbeat: String,
    pub mouse: bool,
    pub menu_index: usize,
    pub hits: HitAreas,
    pub lines: VecDeque<String>,
    pub scroll: usize,
    pub events: Vec<EventEntry>,
    pub log_scroll: usize,
    pub detail_scroll: usize,
    pub list_offset: usize,
    pub status: String,
    /// A job started here is running / its output is still shown on the board.
    pub running: bool,
    pub show_output: bool,
    pub(super) follow_tail: bool,
    /// Rendered (wrapped) row counts and the visible height, from the last draw.
    pub(super) stream_rows: usize,
    pub(super) log_rows: usize,
    pub(super) detail_rows: usize,
    pub(super) viewport: usize,
    pub(super) list_viewport: usize,
    pub(super) wrap_width: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            view: View::Board,
            log_mode: LogMode::All,
            show_help: false,
            confirm: None,
            cards: Vec::new(),
            card_index: 0,
            chosen: false,
            repos: Vec::new(),
            reviewers: Vec::new(),
            reviewer_checks: HashMap::new(),
            checking_reviewers: false,
            refreshing: false,
            updated: String::new(),
            warning: String::new(),
            refresh_failed: false,
            account: String::from("확인 중"),
            daemon: String::from("확인 중"),
            heartbeat: String::new(),
            mouse: true,
            menu_index: 0,
            hits: HitAreas::default(),
            lines: VecDeque::new(),
            scroll: 0,
            events: Vec::new(),
            log_scroll: 0,
            detail_scroll: 0,
            list_offset: 0,
            status: String::new(),
            running: false,
            show_output: false,
            follow_tail: true,
            stream_rows: 0,
            log_rows: 0,
            detail_rows: 0,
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

    pub(super) fn clamp_log_scroll(&mut self) {
        self.log_scroll = self
            .log_scroll
            .min(self.log_rows.saturating_sub(self.viewport));
    }

    pub(super) fn clamp_detail_scroll(&mut self) {
        self.detail_scroll = self
            .detail_scroll
            .min(self.detail_rows.saturating_sub(self.viewport));
    }

    /// Panes that scroll text rather than select an item.
    fn scrolls(&self) -> bool {
        matches!(self.view, View::Detail | View::Logs)
    }

    fn scroll_by(&mut self, delta: isize) {
        if self.view == View::Detail {
            self.detail_scroll = self.detail_scroll.saturating_add_signed(delta);
            self.clamp_detail_scroll();
        } else if self.log_mode == LogMode::Output {
            self.scroll = self
                .scroll
                .saturating_add_signed(delta)
                .min(self.max_scroll());
            self.follow_tail = self.scroll == self.max_scroll();
        } else {
            self.log_scroll = self.log_scroll.saturating_add_signed(delta);
            self.clamp_log_scroll();
        }
    }

    /// The PR being reviewed on this computer, by this dashboard or the daemon.
    pub(super) fn reviewing(&self) -> Option<&Card> {
        self.cards.iter().find(|c| c.group == Group::Running)
    }

    pub(super) fn selected(&self) -> Option<&Card> {
        self.cards.get(self.card_index)
    }

    /// Replace the cards but stay on the same PR even if its position changed.
    pub(super) fn set_cards(&mut self, cards: Vec<Card>) {
        let previous = self
            .selected()
            .filter(|_| self.chosen)
            .map(|c| (c.row.repo.clone(), c.row.number));
        self.cards = cards;
        let found =
            previous.and_then(|(repo, number)| self.cards.iter().position(|c| c.is(&repo, number)));
        if found.is_none() {
            self.detail_scroll = 0;
        }
        let last = self.cards.len().saturating_sub(1);
        self.card_index = match found {
            Some(i) => i,
            None if self.chosen => self.card_index.min(last),
            None => 0,
        };
    }

    pub(super) fn list_selection(&mut self) -> (&mut usize, usize) {
        if self.view == View::Menu {
            (
                &mut self.menu_index,
                MENU.len() + self.repos.len() + self.reviewers.len(),
            )
        } else {
            (&mut self.card_index, self.cards.len())
        }
    }

    fn select(&mut self, item: usize) {
        let (selected, len) = self.list_selection();
        let item = item.min(len.saturating_sub(1));
        if *selected != item {
            *selected = item;
            self.detail_scroll = 0;
        }
        self.chosen |= self.view != View::Menu;
    }

    /// Move within the focused pane: select in a list, scroll in a text pane.
    fn move_by(&mut self, rows: isize) {
        if self.scrolls() {
            self.scroll_by(rows);
        } else {
            let item = self.list_selection().0.saturating_add_signed(rows);
            self.select(item);
        }
    }

    fn move_to(&mut self, end: bool) {
        self.move_by(if end { isize::MAX } else { isize::MIN + 1 });
    }

    fn page(&self) -> isize {
        let rows = if self.scrolls() {
            self.viewport
        } else {
            self.list_viewport
        };
        rows.saturating_sub(1).max(1) as isize
    }

    pub fn key(&mut self, event: KeyEvent) -> Action {
        if event.kind == KeyEventKind::Release {
            return Action::None;
        }
        let press = event.kind == KeyEventKind::Press;
        if press {
            // A message stays until the next key; the job output keeps a copy.
            self.status.clear();
        }
        if self.confirm.is_some() {
            if !press {
                return Action::None;
            }
            // A quick Esc, Enter arrives as Alt+Enter and must not confirm.
            let plain = event.modifiers.is_empty();
            return match event.code {
                KeyCode::Enter | KeyCode::Char('y') if plain => Action::Accept,
                KeyCode::Char('p') if matches!(self.confirm, Some(Confirm::Review { .. })) => {
                    Action::Preview
                }
                KeyCode::Esc | KeyCode::Char('n' | 'c' | 'q') => {
                    self.confirm = None;
                    Action::None
                }
                _ => Action::None,
            };
        }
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
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::PageDown => self.move_by(self.page()),
            KeyCode::PageUp => self.move_by(-self.page()),
            KeyCode::Home | KeyCode::Char('g') => self.move_to(false),
            KeyCode::End | KeyCode::Char('G') => self.move_to(true),
            // Everything below acts once per key press, not while it is held.
            _ if !press => {}
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Char('x') => return Action::Stop,
            KeyCode::Char('r') => return Action::Refresh,
            KeyCode::Char('o') if matches!(self.view, View::Board | View::Detail) => {
                return Action::OpenPr;
            }
            KeyCode::Char('l') if self.view == View::Logs => self.view = View::Board,
            KeyCode::Char('l') => {
                self.view = View::Logs;
                // The output also holds the reasons of a failed PR refresh.
                if self.running || self.refresh_failed {
                    self.log_mode = LogMode::Output;
                }
            }
            KeyCode::Char('e') if self.view == View::Logs => {
                self.log_scroll = 0;
                self.log_mode = match self.log_mode {
                    LogMode::All => LogMode::Errors,
                    LogMode::Errors => LogMode::Output,
                    LogMode::Output => LogMode::All,
                };
            }
            KeyCode::Char(',') if self.view == View::Menu => self.view = View::Board,
            KeyCode::Char(',') => self.view = View::Menu,
            KeyCode::Char('a') => return Action::AutoReview,
            KeyCode::Enter
                if matches!(self.view, View::Board | View::Detail) && !self.cards.is_empty() =>
            {
                self.chosen = true;
                return Action::Primary;
            }
            KeyCode::Right if self.view == View::Board && !self.cards.is_empty() => {
                self.chosen = true;
                self.view = View::Detail;
            }
            KeyCode::Enter | KeyCode::Char(' ') if self.view == View::Menu => {
                return Action::Activate;
            }
            KeyCode::Left if self.view == View::Detail => self.view = View::Board,
            KeyCode::Esc if self.view != View::Board => self.view = View::Board,
            KeyCode::Esc => self.show_output = self.running,
            KeyCode::Char('m') => {
                self.mouse = !self.mouse;
                return Action::ToggleMouse;
            }
            _ => {}
        }
        Action::None
    }

    pub fn click(&mut self, event: MouseEvent) -> Action {
        if !self.mouse || self.show_help || self.confirm.is_some() {
            return Action::None;
        }
        let pos = Position::new(event.column, event.row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if self.hits.list.contains(pos) {
                    if self.view == View::Detail {
                        self.view = View::Board;
                    }
                    if self.hits.list_rows.contains(pos)
                        && let Some(Some(item)) = self
                            .hits
                            .items
                            .get(usize::from(event.row - self.hits.list_rows.y))
                    {
                        self.select(*item);
                    }
                } else if self.view == View::Board
                    && self.hits.detail.contains(pos)
                    && !self.cards.is_empty()
                {
                    self.chosen = true;
                    self.view = View::Detail;
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let delta = if event.kind == MouseEventKind::ScrollUp {
                    -1
                } else {
                    1
                };
                self.move_by(if self.scrolls() { 3 * delta } else { delta });
            }
            _ => {}
        }
        Action::None
    }
}
