use a2review_core::doctor::CheckSeverity;
use a2review_core::events::{EventEntry, EventKind};
use chrono::Local;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use unicode_width::UnicodeWidthChar;

use crate::tui::{
    prs::{Card, Group, Primary},
    state::{
        Confirm, HitAreas, LogMode, MENU, MENU_AUTH, MENU_UPDATE, Reviewer, State, View, clean,
    },
};

/// List and detail side by side from this width; below it only the focused one.
const SPLIT_MIN_WIDTH: u16 = 80;
/// The job output goes under the board only when both stay readable.
const OUTPUT_MIN_HEIGHT: u16 = 12;
const LOG_EVENTS: usize = 200;

/// `{}` is what Enter does with the selected PR.
const BOARD_HINTS: [&str; 5] = [
    "Enter {}  → 상세  o GitHub  a 자동 리뷰  r 새로고침  l 기록  , 설정  ? 도움말  q 종료",
    "Enter {}  o GitHub  a 자동 리뷰  l 기록  , 설정  ? 도움말  q 종료",
    "Enter {}  a 자동 리뷰  , 설정  ? 도움말  q 종료",
    "Enter {}  ? 도움말  q 종료",
    "? 도움말  q 종료",
];
const DETAIL_HINTS: [&str; 2] = [
    "Enter {}  ↑/↓ 스크롤  ← 목록  o GitHub  l 기록  ? 도움말  q 종료",
    "← 목록  ? 도움말  q 종료",
];
const LOG_HINTS: [&str; 2] = [
    "↑/↓ 스크롤  e 보기 전환  Esc 목록  ? 도움말  q 종료",
    "Esc 목록  ? 도움말  q 종료",
];
const MENU_HINTS: [&str; 2] = [
    "↑/↓ 이동  Enter 실행·전환  Esc 목록  ? 도움말  q 종료",
    "Esc 목록  ? 도움말  q 종료",
];
const HELP: [(&str, &str); 16] = [
    ("↑ / ↓, j / k", "PR 이동, 상세·기록은 한 줄 스크롤"),
    ("PgUp / PgDn", "한 페이지 이동"),
    ("Home / End", "처음 / 끝"),
    ("Enter", "PR 상태에 맞는 동작: 리뷰, 다시 리뷰, GitHub"),
    ("→", "선택한 PR 상세"),
    ("a", "자동 리뷰 켜기·끄기"),
    ("← / Esc", "목록으로 돌아가기"),
    ("o", "선택한 PR을 GitHub에서 열기"),
    ("r", "PR 목록 새로고침 (60초마다 자동)"),
    ("l", "전체 기록 (e: 전체·오류만·실행 출력)"),
    (",", "설정: 저장소, 계정, 업데이트, 리뷰어"),
    ("x / Ctrl-c", "여기서 시작한 리뷰 중단"),
    ("m", "마우스 켜기·끄기 (끄면 텍스트 복사 가능)"),
    ("Ctrl-d / Ctrl-u", "반 페이지 이동"),
    ("?", "이 도움말"),
    ("q", "종료"),
];
const MENU_HELP: [&str; MENU.len()] = [
    "저장소를 추가, 삭제하거나 리뷰 방식을 바꿉니다.",
    "GitHub 계정에 로그인하거나 로그아웃합니다.",
    "새 버전을 확인하고 설치합니다. 진행 중인 리뷰가 끝날 때까지 기다립니다.",
];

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
    fn strong(&self, fg: Color) -> Style {
        if self.color {
            self.fg(fg).add_modifier(Modifier::BOLD)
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
    fn group(&self, group: Group) -> Style {
        match group {
            Group::Attention => self.strong(Color::Red),
            Group::Running => self.strong(Color::Yellow),
            Group::Waiting => self.strong(Color::Cyan),
            Group::Done => self.strong(Color::Green),
            Group::Excluded => self.muted(),
        }
    }
}

pub(in crate::tui) fn render(frame: &mut Frame<'_>, state: &mut State, color: bool) {
    let area = frame.area();
    let styles = Styles { color };
    let [header, body, message, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(u16::from(!state.status.is_empty())),
        Constraint::Length(1),
    ])
    .areas(area);
    render_header(frame, state, &styles, header);
    state.hits = HitAreas::default();

    let split = body.width >= SPLIT_MIN_WIDTH;
    if state.view == View::Logs {
        render_logs(frame, state, &styles, body);
    } else {
        let (list, side) = if split {
            let width = (body.width * 9 / 20).clamp(36, 60);
            let [list, side] =
                Layout::horizontal([Constraint::Length(width), Constraint::Min(0)]).areas(body);
            (list, side)
        } else if state.view == View::Detail {
            (Rect::default(), body)
        } else {
            (body, Rect::default())
        };
        // The output shares the detail column, or the only column there is.
        let output = state.show_output && state.view != View::Menu;
        let share = |area: Rect| {
            if output && area.height >= OUTPUT_MIN_HEIGHT {
                let [top, bottom] =
                    Layout::vertical([Constraint::Percentage(55), Constraint::Min(0)]).areas(area);
                (top, bottom)
            } else {
                (area, Rect::default())
            }
        };
        let (list, side, bottom) = if side.is_empty() {
            let (list, bottom) = share(list);
            (list, side, bottom)
        } else {
            let (side, bottom) = share(side);
            (list, side, bottom)
        };
        render_list(frame, state, &styles, list);
        if state.view == View::Menu {
            render_menu_help(frame, state, &styles, side);
        } else {
            render_detail(frame, state, &styles, side);
        }
        render_output(frame, state, &styles, bottom);
    }

    let width = usize::from(area.width);
    frame.render_widget(
        Paragraph::new(truncate(&format!(" {}", clean(&state.status)), width))
            .style(styles.strong(Color::Yellow)),
        message,
    );
    let hints: &[&str] = match state.view {
        View::Board => &BOARD_HINTS,
        View::Detail => &DETAIL_HINTS,
        View::Logs => &LOG_HINTS,
        View::Menu => &MENU_HINTS,
    };
    frame.render_widget(
        Paragraph::new(hint_text(hints, enter_hint(state), width)).style(styles.muted()),
        footer,
    );
    if state.show_help {
        render_help(frame, &styles, area);
    }
    if let Some(confirm) = &state.confirm {
        render_confirm(frame, state, confirm, &styles, area);
    }
}

/// The longest hint line that fits.
fn hint_text(hints: &[&str], enter: &str, width: usize) -> String {
    let hints: Vec<_> = hints.iter().map(|h| h.replace("{}", enter)).collect();
    let hint = hints
        .iter()
        .find(|hint| text_width(hint) < width)
        .or(hints.last())
        .cloned()
        .unwrap_or_default();
    truncate(&format!(" {hint}"), width)
}

fn enter_hint(state: &State) -> &'static str {
    match state.selected().map(Card::primary) {
        Some(Primary::Review) => "리뷰",
        Some(Primary::Retry) => "다시 리뷰",
        Some(Primary::Open) => "GitHub",
        Some(Primary::Detail) | None => "상세",
    }
}

fn render_header(frame: &mut Frame<'_>, state: &State, styles: &Styles, area: Rect) {
    const TITLE: &str = " A2 REVIEW ";
    let width = usize::from(area.width);
    let title = truncate(TITLE, width);
    let rest = status_line(state, width.saturating_sub(text_width(&title)));
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(title, styles.strong(Color::Cyan)),
            Span::raw(rest),
        ])),
        area,
    );
}

/// Only what tells the user whether reviews can run: daemon, account, last poll.
fn status_line(state: &State, width: usize) -> String {
    let mut parts = vec![
        format!("자동 리뷰 {}", short_daemon(&state.daemon)),
        format!("GitHub {}", account(state)),
    ];
    if !state.heartbeat.is_empty() {
        parts.push(clean(&state.heartbeat));
    }
    // Drop the least important part first, then truncate.
    while parts.len() > 2 && text_width(&parts.join(" · ")) + 1 > width {
        parts.pop();
    }
    truncate(&format!(" {}", parts.join(" · ")), width)
}

/// Whether automatic review is on, or `None` if that could not be read.
pub(in crate::tui) fn daemon_on(raw: &str) -> Option<bool> {
    let shown = short_daemon(raw);
    if shown.starts_with('●') {
        Some(true)
    } else if shown.starts_with('○') || shown == "설치 안 됨" {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn short_daemon(raw: &str) -> String {
    let raw = clean(raw);
    let low = raw.to_lowercase();
    if low.starts_with("not loaded") || low.contains("/ inactive") || low.contains("/ failed") {
        "○ 꺼짐".into()
    } else if low.starts_with("loaded") || low.contains("/ active") {
        "● 켜짐".into()
    } else if low.contains("not-found") {
        "설치 안 됨".into()
    } else if raw.starts_with("확인 실패") {
        // One line has no room for the full error; `a2review doctor` shows it.
        "확인 실패".into()
    } else if low == "unsupported os" {
        "지원 안 됨".into()
    } else {
        raw
    }
}

enum Row {
    Title(String, Style),
    Item(usize, Line<'static>),
}

fn board_rows(state: &State, styles: &Styles, width: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut group = None;
    for (i, card) in state.cards.iter().enumerate() {
        if group != Some(card.group) {
            group = Some(card.group);
            let count = state.cards.iter().filter(|c| c.group == card.group).count();
            rows.push(Row::Title(
                format!("{} {count}", card.group.title()),
                styles.group(card.group),
            ));
        }
        let selected = i == state.card_index;
        let head = format!(
            "{}{} {}#{} ",
            if selected { "› " } else { "  " },
            card.group.symbol(),
            repo_name(state, card),
            card.row.number
        );
        let line = truncate(&format!("{head}{}  {}", card.label, card.row.title), width);
        rows.push(Row::Item(
            i,
            Line::styled(
                line,
                if selected {
                    styles.strong(Color::Cyan)
                } else {
                    Style::default()
                },
            ),
        ));
    }
    rows
}

/// The owner only matters when two connected repositories share a name.
fn repo_name(state: &State, card: &Card) -> String {
    let name = |slug: &str| slug.rsplit('/').next().unwrap_or(slug).to_owned();
    let own = name(&card.row.repo);
    let shared = state
        .repos
        .iter()
        .any(|(slug, _)| *slug != card.row.repo && name(slug).eq_ignore_ascii_case(&own));
    clean(if shared { &card.row.repo } else { &own })
}

/// The account without the hint that follows it.
fn account(state: &State) -> String {
    let account = clean(&state.account);
    match account.split_once(" (") {
        Some((head, _)) => head.to_owned(),
        None => account,
    }
}

fn reviewer_status(state: &State, reviewer: &Reviewer) -> (&'static str, &'static str) {
    if !reviewer.enabled {
        return ("○", "꺼짐");
    }
    match state.reviewer_checks.get(&reviewer.id) {
        Some((CheckSeverity::Ok, _)) => ("●", "준비됨"),
        Some((CheckSeverity::Warn, _)) => ("!", "건너뜀"),
        Some((CheckSeverity::Fail, _)) => ("!", "실행 불가"),
        None if state.checking_reviewers => ("·", "확인 중"),
        None => ("·", "미확인"),
    }
}

/// What the selected settings row does or means.
fn menu_help(state: &State) -> Vec<String> {
    if let Some(text) = MENU_HELP.get(state.menu_index) {
        return vec![(*text).into()];
    }
    let i = state.menu_index - MENU.len();
    if let Some((repo, enabled)) = state.repos.get(i) {
        return vec![
            repo.clone(),
            String::new(),
            if *enabled {
                "Enter로 끕니다. 리뷰하지 않고 PR 목록에서도 빠집니다."
            } else {
                "Enter로 켭니다. 자동 리뷰가 켜져 있으면 다음 점검부터 새 커밋을 리뷰합니다."
            }
            .into(),
        ];
    }
    let Some(r) = state.reviewers.get(i - state.repos.len()) else {
        return Vec::new();
    };
    let check = state.reviewer_checks.get(&r.id).filter(|_| r.enabled);
    let mut text = vec![
        format!("{} · {} 계열", r.id, r.family),
        format!("모델  {}", r.model),
        String::new(),
        match check.map(|(status, _)| status) {
            _ if !r.enabled => "꺼져 있어 리뷰에 쓰지 않습니다. Enter로 켜면 PR diff를 이 모델에 보낼 수 있습니다.",
            Some(CheckSeverity::Ok) => {
                "CLI를 실행할 수 있습니다. 모델 로그인은 a2review doctor --smoke로 확인하세요."
            }
            Some(CheckSeverity::Warn) => {
                "읽기 전용 격리를 확인하지 못해 리뷰에서 건너뜁니다. a2review doctor --smoke로 확인하세요."
            }
            Some(CheckSeverity::Fail) => "CLI를 실행하지 못했습니다. 설치 상태와 경로를 확인하세요.",
            None if state.checking_reviewers => "CLI를 실행할 수 있는지 확인하는 중입니다.",
            None => "CLI를 실행할 수 있는지 확인하지 못했습니다. r을 눌러 다시 확인하세요.",
        }
        .into(),
    ];
    if let Some((_, detail)) = check {
        text.push(format!("내용  {detail}"));
    }
    text.push(String::new());
    if r.enabled {
        text.push("Enter로 끕니다. 다음 리뷰부터 쓰지 않습니다.".into());
    }
    text.push("추가하거나 모델을 바꾸려면 설정 파일(config.toml)을 고치세요.".into());
    text
}

fn menu_rows(state: &State, styles: &Styles, width: usize) -> Vec<Row> {
    let title = |text: &str| Row::Title(text.into(), styles.muted());
    let mut rows = vec![title("관리")];
    let repos = state.repos.iter().map(|(repo, enabled)| {
        let (mark, word) = if *enabled {
            ("●", "켜짐")
        } else {
            ("○", "꺼짐")
        };
        format!("{mark} {word} {}", clean(repo))
    });
    let actions = MENU.iter().enumerate().map(|(i, name)| match i {
        MENU_AUTH => format!("{name}  {}", account(state)),
        MENU_UPDATE => format!("{name}  현재 v{}", env!("CARGO_PKG_VERSION")),
        _ => (*name).to_owned(),
    });
    let reviewers = state.reviewers.iter().map(|r| {
        let (mark, word) = reviewer_status(state, r);
        clean(&format!("{mark} {word} {} ({})", r.id, r.model))
    });
    for (i, text) in actions.chain(repos).chain(reviewers).enumerate() {
        if i == MENU.len() && !state.repos.is_empty() {
            rows.push(title("저장소"));
        }
        if i == MENU.len() + state.repos.len() {
            rows.push(title("리뷰어"));
        }
        let selected = i == state.menu_index;
        let prefix = if selected { "› " } else { "  " };
        rows.push(Row::Item(
            i,
            Line::styled(
                truncate(&format!("{prefix}{text}"), width),
                if selected {
                    styles.strong(Color::Cyan)
                } else {
                    Style::default()
                },
            ),
        ));
    }
    rows
}

fn empty_board(state: &State) -> &'static str {
    if state.account.starts_with("미로그인") {
        "GitHub 로그인이 필요합니다. , 를 누르고 GitHub 계정을 선택하세요."
    } else if state.account.starts_with("미설치") {
        "GitHub CLI(gh)가 필요합니다. https://cli.github.com 에서 설치하세요."
    } else if state.repos.is_empty() {
        "연결된 저장소가 없습니다. , 를 누르고 저장소 추가·관리를 선택하세요."
    } else if !state.repos.iter().any(|(_, enabled)| *enabled) {
        "켜진 저장소가 없습니다. , 를 누르고 저장소를 켜세요."
    } else if !state.updated.is_empty() {
        "열린 PR이 없습니다."
    } else if state.refreshing || !state.refresh_failed {
        "PR을 불러오는 중입니다."
    } else {
        "PR을 불러오지 못했습니다. l 을 눌러 원인을 확인하세요."
    }
}

fn render_list(frame: &mut Frame<'_>, state: &mut State, styles: &Styles, area: Rect) {
    if area.is_empty() {
        state.list_viewport = 0;
        return;
    }
    let (selected, len) = state.list_selection();
    *selected = (*selected).min(len.saturating_sub(1));
    let selected = *selected;
    let menu = state.view == View::Menu;
    let title = if menu {
        String::from(" 설정 ")
    } else {
        let mut title = format!(" 열린 PR {} ", state.cards.len());
        if state.refreshing {
            title.push_str("· 갱신 중 ");
        } else if !state.updated.is_empty() {
            title.push_str(&format!("· {} 갱신 ", state.updated));
        }
        title
    };
    let inner_width = usize::from(area.width.saturating_sub(2));
    let mut block = Block::bordered()
        .title(truncate(&title, inner_width))
        .border_style(styles.border(state.view != View::Detail));
    if !menu && !state.warning.is_empty() {
        block = block.title_bottom(Line::styled(
            truncate(&format!(" ! {} ", state.warning), inner_width),
            styles.strong(Color::Yellow),
        ));
    }
    let inner = block.inner(area);
    let height = usize::from(inner.height);
    state.list_viewport = height;
    let rows = if menu {
        menu_rows(state, styles, inner_width)
    } else {
        board_rows(state, styles, inner_width)
    };
    if rows.is_empty() {
        state.list_offset = 0;
        let text = wrap(empty_board(state), inner_width);
        frame.render_widget(
            Paragraph::new(text.into_iter().map(Line::raw).collect::<Vec<_>>()).block(block),
            area,
        );
        state.hits.list = area;
        return;
    }
    let at = rows
        .iter()
        .position(|row| matches!(row, Row::Item(i, _) if *i == selected))
        .unwrap_or(0);
    // Keep a section title visible above its first item.
    let first = match at.checked_sub(1).map(|i| &rows[i]) {
        Some(Row::Title(..)) if height > 1 => at - 1,
        _ => at,
    };
    state.list_offset = state
        .list_offset
        .min(rows.len().saturating_sub(height))
        .min(first)
        .max((at + 1).saturating_sub(height));
    let mut items = Vec::new();
    let mut lines = Vec::new();
    for row in rows.into_iter().skip(state.list_offset).take(height) {
        match row {
            Row::Title(text, style) => {
                items.push(None);
                lines.push(Line::styled(truncate(&text, inner_width), style));
            }
            Row::Item(i, line) => {
                items.push(Some(i));
                lines.push(line);
            }
        }
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
    state.hits.list = area;
    state.hits.list_rows = inner;
    state.hits.items = items;
}

fn render_menu_help(frame: &mut Frame<'_>, state: &State, styles: &Styles, area: Rect) {
    let width = usize::from(area.width.saturating_sub(2));
    let lines: Vec<Line> = menu_help(state)
        .iter()
        // `wrap` drops empty text.
        .flat_map(|t| {
            if t.is_empty() {
                vec![String::new()]
            } else {
                wrap(&clean(t), width)
            }
        })
        .map(Line::raw)
        .collect();
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(" 설명 ")
                .border_style(styles.border(false)),
        ),
        area,
    );
}

fn detail_lines(state: &State, styles: &Styles, width: usize) -> Vec<Line<'static>> {
    let Some(card) = state.selected() else {
        return Vec::new();
    };
    let row = &card.row;
    let mut lines = Vec::new();
    let mut add = |text: String, style: Style| {
        lines.extend(
            wrap(&clean(&text), width)
                .into_iter()
                .map(|l| Line::styled(l, style)),
        );
    };
    let plain = Style::default();
    let sha: String = row.head.chars().take(7).collect();
    add(row.title.clone(), styles.strong(Color::Reset));
    add(
        format!("{}#{} · 커밋 {sha}", row.repo, row.number),
        styles.muted(),
    );
    add(String::new(), plain);
    add(
        format!("{} {}", card.group.symbol(), card.label),
        styles.group(card.group),
    );
    add(card.reason.clone(), plain);
    add(String::new(), plain);
    if !row.impl_label.is_empty() {
        add(format!("구현  {}", row.impl_label), plain);
    }
    if let Some(r) = &card.record {
        if !r.reviewer_id.is_empty() {
            add(
                format!("리뷰  {} ({})", r.reviewer_id, r.reviewer_model),
                plain,
            );
        }
        add(
            format!(
                "시각  {}",
                r.updated_at.with_timezone(&Local).format("%m-%d %H:%M")
            ),
            plain,
        );
        if !r.message.is_empty() {
            add(format!("내용  {}", r.message), plain);
        }
    }
    let history: Vec<_> = state
        .events
        .iter()
        .filter(|e| {
            e.pr_number
                .zip(e.repo.as_deref())
                .is_some_and(|(n, repo)| card.is(repo, n))
        })
        .take(8)
        .collect();
    if !history.is_empty() {
        add(String::new(), plain);
        add("최근 기록".into(), styles.muted());
        for event in history {
            add(event_text(event, false), plain);
        }
    }
    lines
}

fn render_detail(frame: &mut Frame<'_>, state: &mut State, styles: &Styles, area: Rect) {
    if area.is_empty() {
        return;
    }
    let focused = state.view == View::Detail;
    let mut block = Block::bordered()
        .title(" 상세 ")
        .border_style(styles.border(focused));
    let inner = block.inner(area);
    let lines = detail_lines(state, styles, usize::from(inner.width));
    state.detail_rows = lines.len();
    let height = usize::from(inner.height);
    if focused {
        state.viewport = height;
        state.clamp_detail_scroll();
    }
    let offset = state.detail_scroll.min(lines.len().saturating_sub(height));
    if offset + height < lines.len() {
        block = block.title_bottom(" ↓ 더 있음 ");
    }
    let visible: Vec<Line> = lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);
    state.hits.detail = area;
}

/// The newest lines of the running job; the log view scrolls through all of them.
fn render_output(frame: &mut Frame<'_>, state: &State, styles: &Styles, area: Rect) {
    if area.is_empty() {
        return;
    }
    let block = Block::bordered()
        .title(if state.running {
            " 진행 중 · x 중단 · l 전체 "
        } else {
            " 실행 결과 · Esc 닫기 · l 전체 "
        })
        .border_style(styles.border(false));
    let inner = block.inner(area);
    let height = usize::from(inner.height);
    // Each line takes at least one row, so older lines cannot be visible.
    let recent = state.lines.len().saturating_sub(height);
    let rows: Vec<String> = state
        .lines
        .iter()
        .skip(recent)
        .flat_map(|line| wrap(line, usize::from(inner.width)))
        .collect();
    let skip = rows.len().saturating_sub(height);
    let visible: Vec<Line> = rows.into_iter().skip(skip).map(Line::raw).collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);
}

fn event_text(event: &EventEntry, with_pr: bool) -> String {
    let kind = match event.kind {
        EventKind::ReviewStarted => "리뷰 시작",
        EventKind::ReviewPosted => "결과 게시",
        EventKind::ReviewFailed => "리뷰 실패",
        EventKind::ReviewerFallback => "리뷰어 교체",
        EventKind::ReviewSkipped => "건너뜀",
        EventKind::NeedsHuman => "사람 확인",
        EventKind::PollError => "점검 오류",
        EventKind::LockBusy => "다른 리뷰 실행 중",
    };
    let target = match (event.repo.as_deref(), event.pr_number) {
        (Some(repo), Some(n)) if with_pr => format!(" {repo}#{n}"),
        (Some(repo), None) if with_pr => format!(" {repo}"),
        _ => String::new(),
    };
    let detail = event
        .diagnostic
        .as_deref()
        .map(|d| format!(" ({d})"))
        .unwrap_or_default();
    clean(&format!(
        "{} {kind}{target} — {}{detail}",
        event.timestamp.with_timezone(&Local).format("%m-%d %H:%M"),
        event.message
    ))
}

fn render_logs(frame: &mut Frame<'_>, state: &mut State, styles: &Styles, area: Rect) {
    let inner = Block::bordered().inner(area);
    let width = usize::from(inner.width);
    state.viewport = usize::from(inner.height);
    let output = state.log_mode == LogMode::Output;
    let rows: Vec<String> = if output {
        state.wrap_width = width;
        state.lines.iter().flat_map(|l| wrap(l, width)).collect()
    } else {
        state
            .events
            .iter()
            .filter(|e| state.log_mode == LogMode::All || e.is_error_or_missing_review())
            .take(LOG_EVENTS)
            .flat_map(|e| wrap(&event_text(e, true), width))
            .collect()
    };
    let offset = if output {
        state.stream_rows = rows.len();
        state.clamp_scroll();
        state.scroll
    } else {
        state.log_rows = rows.len();
        state.clamp_log_scroll();
        state.log_scroll
    };
    let (name, empty) = match state.log_mode {
        LogMode::All => ("전체 기록", "기록된 이벤트가 없습니다."),
        LogMode::Errors => ("오류만", "기록된 오류가 없습니다."),
        LogMode::Output => ("실행 출력", "여기서 시작한 작업이 없습니다."),
    };
    let mut block = Block::bordered()
        .title(truncate(
            &format!(" {name} · e 전환 "),
            usize::from(area.width.saturating_sub(2)),
        ))
        .border_style(styles.border(true));
    if offset + state.viewport < rows.len() {
        block = block.title_bottom(" ↓ 더 있음 (End) ");
    }
    let rows = if rows.is_empty() {
        wrap(empty, width)
    } else {
        rows
    };
    let visible: Vec<Line> = rows
        .into_iter()
        .skip(offset)
        .take(state.viewport)
        .map(Line::raw)
        .collect();
    frame.render_widget(Paragraph::new(visible).block(block), area);
}

fn confirm_text(state: &State, confirm: &Confirm) -> (&'static str, Vec<String>, &'static str) {
    const YES: &str = " Enter 확인 · Esc 취소 ";
    let reviewing = state
        .reviewing()
        .map(|c| format!("{}#{}", c.row.repo, c.row.number));
    match confirm {
        Confirm::Review {
            repo,
            number,
            title,
            reviewers,
            retry,
        } => (
            if *retry { " 다시 리뷰 " } else { " 리뷰 실행 " },
            vec![
                format!("{repo}#{number}  {title}"),
                format!("리뷰어  {}", reviewers.join(", 실패하면 ")),
                String::new(),
                "PR의 diff를 모델 제공사에 보내고 사용 한도를 씁니다.".into(),
                "결과는 GitHub PR에 댓글로 남습니다.".into(),
            ],
            " Enter 실행 · p 미리보기 · Esc 취소 ",
        ),
        Confirm::AutoOn { repos, interval } => (
            " 자동 리뷰 켜기 ",
            vec![
                format!("켜진 저장소 {repos}개의 열린 PR을 {interval}마다 점검해 새 커밋을 리뷰합니다."),
                "리뷰할 때마다 diff를 모델 제공사에 보내고 사용 한도를 쓰며, 결과를 PR 댓글로 남깁니다."
                    .into(),
                "대시보드를 닫아도 계속 실행됩니다.".into(),
            ],
            YES,
        ),
        Confirm::AutoOff => (
            " 자동 리뷰 끄기 ",
            match reviewing {
                Some(pr) if !state.running => vec![
                    format!("지금 끄면 진행 중인 리뷰({pr})가 중단됩니다."),
                    "중단된 PR은 다시 리뷰해야 합니다.".into(),
                ],
                _ => vec!["새 커밋을 더 이상 자동으로 리뷰하지 않습니다.".into()],
            },
            YES,
        ),
        Confirm::Stop(pr) | Confirm::Quit(pr) => (
            if matches!(confirm, Confirm::Stop(_)) {
                " 리뷰 중단 "
            } else {
                " 종료 "
            },
            vec![
                format!("진행 중인 리뷰({pr})가 중단되고 결과는 남지 않습니다."),
                "이미 쓴 사용 한도는 돌아오지 않습니다. 나중에 다시 리뷰할 수 있습니다.".into(),
            ],
            YES,
        ),
    }
}

fn render_confirm(
    frame: &mut Frame<'_>,
    state: &State,
    confirm: &Confirm,
    styles: &Styles,
    area: Rect,
) {
    let (title, text, keys) = confirm_text(state, confirm);
    let width = area.width.min(68);
    let inner = usize::from(width.saturating_sub(4));
    let lines: Vec<Line> = text
        .iter()
        .flat_map(|t| wrap(&clean(t), inner))
        .map(|l| Line::raw(format!(" {l}")))
        .collect();
    let height = (lines.len() as u16 + 2).min(area.height);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, rect);
    // The keys are on the border, so a small terminal never cuts them off.
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::bordered()
                .title(Line::styled(title, styles.strong(Color::Yellow)))
                .title_bottom(Line::styled(keys, styles.strong(Color::Cyan)))
                .border_style(styles.border(true)),
        ),
        rect,
    );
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

#[cfg(all(test, unix))]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::tui::{prs::tests::card, state::Action};
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    /// Rows with the blank second cell of wide characters removed.
    fn draw(state: &mut State, w: u16, h: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|frame| render(frame, state, true)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let symbol = buffer[(x, y)].symbol();
                    row.push_str(symbol);
                    x += (text_width(symbol) as u16).max(1);
                }
                row
            })
            .collect()
    }

    fn press(state: &mut State, code: KeyCode) -> Action {
        state.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn board() -> State {
        let mut state = State::default();
        state.account = "@fixture".into();
        state.daemon = "loaded (io.a2review.daemon)".into();
        state.heartbeat = "마지막 점검 21:40".into();
        state.repos = vec![("demo/one".into(), true)];
        state.updated = "21:41".into();
        state.set_cards(vec![
            card("demo/one", 7, Group::Attention),
            card("demo/one", 5, Group::Waiting),
            card("demo/one", 4, Group::Waiting),
            card("demo/one", 3, Group::Done),
        ]);
        state
    }

    #[test]
    fn first_screen_shows_attention_reason_status_and_keys() {
        for (w, h) in [(80, 24), (120, 40)] {
            let mut state = board();
            let rows = draw(&mut state, w, h);
            let screen = rows.join("\n");
            for text in [
                "자동 리뷰 ● 켜짐",
                "@fixture",
                "조치 필요 1",
                "› ! one#7 실패",
                "대기 2",
                "완료 1",
                "리뷰 실행 실패.",
                "demo/one#7",
            ] {
                assert!(screen.contains(text), "{w}x{h} {text}\n{screen}");
            }
            let footer = rows.last().unwrap();
            for key in ["o GitHub", "a 자동 리뷰", ", 설정", "? 도움말", "q 종료"] {
                assert!(footer.contains(key), "{w}x{h} {footer}");
            }
            // A message gets its own line and leaves the keys in place.
            state.status = "저장했습니다.".into();
            let rows = draw(&mut state, w, h);
            assert!(rows[usize::from(h) - 2].contains("저장했습니다."));
            assert!(rows.last().unwrap().contains("q 종료"));
        }
    }

    #[test]
    fn no_color_uses_no_styles_and_tiny_terminals_do_not_panic() {
        let mut state = board();
        state.show_output = true;
        for view in [View::Board, View::Detail, View::Logs, View::Menu] {
            state.view = view;
            for (w, h) in [(1, 1), (10, 3), (20, 5), (60, 20), (100, 30)] {
                for help in [false, true] {
                    state.show_help = help;
                    state.confirm = help.then_some(Confirm::AutoOff);
                    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                    terminal
                        .draw(|frame| render(frame, &mut state, false))
                        .unwrap();
                    assert!(terminal.backend().buffer().content.iter().all(|cell| {
                        cell.fg == Color::Reset
                            && cell.bg == Color::Reset
                            && cell.modifier.is_empty()
                    }));
                }
            }
        }
    }

    #[test]
    fn a_review_question_fits_the_screen_and_only_enter_accepts_it() {
        let ask = || Confirm::Review {
            repo: "demo/one".into(),
            number: 7,
            title: "긴 제목 ".repeat(20),
            reviewers: vec!["codex-cli (model-x)".into(), "agy (model-y)".into()],
            retry: false,
        };
        let mut state = board();
        for (w, h) in [(50, 18), (80, 24), (120, 40)] {
            state.confirm = Some(ask());
            let screen = draw(&mut state, w, h).join("\n");
            for text in [
                "demo/one#7",
                "codex-cli",
                "댓글로",
                "Enter 실행",
                "p 미리보기",
                "Esc 취소",
            ] {
                assert!(screen.contains(text), "{w}x{h} {text}\n{screen}");
            }
        }
        // Unrelated keys neither answer the question nor reach the board.
        for key in ['x', 'a', 'j', 'o', ' '] {
            assert_eq!(press(&mut state, KeyCode::Char(key)), Action::None);
            assert!(state.confirm.is_some());
        }
        let alt_enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(state.key(alt_enter), Action::None);
        assert_eq!(press(&mut state, KeyCode::Char('p')), Action::Preview);
        assert_eq!(press(&mut state, KeyCode::Enter), Action::Accept);
        assert_eq!(press(&mut state, KeyCode::Esc), Action::None);
        assert!(state.confirm.is_none());
        // A preview only makes sense for a review.
        state.confirm = Some(Confirm::Stop("demo/one#7".into()));
        assert_eq!(press(&mut state, KeyCode::Char('p')), Action::None);
        assert!(state.confirm.is_some());
    }

    #[test]
    fn selection_follows_the_pr_when_a_refresh_reorders_the_list() {
        // Repositories arrive one by one; the most urgent PR leads until a key.
        let mut state = State::default();
        state.set_cards(vec![card("demo/one", 5, Group::Waiting)]);
        state.set_cards(vec![
            card("demo/one", 7, Group::Attention),
            card("demo/one", 5, Group::Waiting),
        ]);
        assert_eq!(state.selected().unwrap().row.number, 7);
        press(&mut state, KeyCode::Down);
        assert_eq!(state.selected().unwrap().row.number, 5);
        state.set_cards(vec![
            card("demo/one", 9, Group::Attention),
            card("demo/one", 7, Group::Attention),
            card("demo/one", 5, Group::Done),
        ]);
        assert_eq!(state.selected().unwrap().row.number, 5);
        // The PR was closed: stay in range.
        state.set_cards(vec![card("demo/one", 9, Group::Attention)]);
        assert_eq!(state.selected().unwrap().row.number, 9);
        state.set_cards(Vec::new());
        assert!(state.selected().is_none());
        assert_eq!(press(&mut state, KeyCode::Enter), Action::None);
        assert_eq!(state.view, View::Board);
    }

    #[test]
    fn narrow_terminal_opens_the_detail_with_the_arrow_key() {
        let mut state = board();
        let screen = draw(&mut state, 60, 20).join("\n");
        assert!(screen.contains("one#7") && !screen.contains("리뷰 실행 실패."));
        press(&mut state, KeyCode::Right);
        let screen = draw(&mut state, 60, 20).join("\n");
        assert!(screen.contains("리뷰 실행 실패.") && !screen.contains("조치 필요"));
        press(&mut state, KeyCode::Left);
        assert!(draw(&mut state, 60, 20).join("\n").contains("조치 필요"));
    }

    #[test]
    fn keys_reach_every_view_and_escape_never_stops_a_job() {
        let mut state = board();
        state.running = true;
        state.show_output = true;
        state.push_line("job line");
        assert!(draw(&mut state, 100, 30).join("\n").contains("job line"));
        assert_eq!(press(&mut state, KeyCode::Esc), Action::None);
        assert!(state.show_output, "a running job stays visible");
        assert_eq!(press(&mut state, KeyCode::Char('x')), Action::Stop);
        assert_eq!(press(&mut state, KeyCode::Char('o')), Action::OpenPr);
        assert_eq!(press(&mut state, KeyCode::Char('r')), Action::Refresh);
        press(&mut state, KeyCode::Char('l'));
        assert_eq!((state.view, state.log_mode), (View::Logs, LogMode::Output));
        press(&mut state, KeyCode::Char('e'));
        assert_eq!(state.log_mode, LogMode::All);
        press(&mut state, KeyCode::Esc);
        state.running = false;
        press(&mut state, KeyCode::Esc);
        assert!(!state.show_output);

        press(&mut state, KeyCode::Char(','));
        assert_eq!(state.view, View::Menu);
        assert_eq!(press(&mut state, KeyCode::Char('o')), Action::None);
        press(&mut state, KeyCode::End);
        assert_eq!(state.menu_index, MENU.len());
        let screen = draw(&mut state, 100, 30).join("\n");
        assert!(screen.contains("› ● 켜짐 demo/one"), "{screen}");
        assert_eq!(press(&mut state, KeyCode::Enter), Action::Activate);

        // Each reviewer shows its state and, when selected, the reason.
        state.reviewers = [
            ("ready", true),
            ("broken", true),
            ("new", true),
            ("off", false),
        ]
        .map(|(id, enabled)| Reviewer {
            id: id.into(),
            model: "m".into(),
            family: "gpt".into(),
            enabled,
        })
        .into();
        state.reviewer_checks = [
            ("ready".into(), (CheckSeverity::Ok, String::new())),
            (
                "broken".into(),
                (CheckSeverity::Fail, "no such file".into()),
            ),
        ]
        .into();
        press(&mut state, KeyCode::Down);
        press(&mut state, KeyCode::Down);
        let screen = draw(&mut state, 80, 24).join("\n");
        for text in [
            "GitHub 계정  @fixture",
            "● 준비됨 ready (m)",
            "› ! 실행 불가 broken (m)",
            "· 미확인 new (m)",
            "○ 꺼짐 off (m)",
            "no such file",
        ] {
            assert!(screen.contains(text), "{text}\n{screen}");
        }
        press(&mut state, KeyCode::Char('?'));
        assert!(
            draw(&mut state, 100, 30)
                .join("\n")
                .contains("키보드 도움말")
        );
        press(&mut state, KeyCode::Esc);
        assert_eq!((state.show_help, state.view), (false, View::Menu));
    }

    #[test]
    fn clicks_skip_section_titles_in_a_scrolled_list() {
        let mut state = board();
        let cards = (0..50)
            .map(|i| {
                let group = if i < 25 {
                    Group::Attention
                } else {
                    Group::Waiting
                };
                card("demo/one", 100 - i, group)
            })
            .collect();
        state.set_cards(cards);
        draw(&mut state, 100, 20);
        assert_eq!(state.hits.items[..2], [None, Some(0)]);
        for _ in 0..30 {
            press(&mut state, KeyCode::Down);
        }
        draw(&mut state, 100, 20);
        assert!(state.list_offset > 0);
        assert!(state.hits.items.contains(&Some(30)));
        let title = state.hits.items.iter().position(Option::is_none).unwrap();
        let click = |state: &mut State, row: usize| {
            state.click(MouseEvent {
                column: state.hits.list_rows.x,
                row: state.hits.list_rows.y + row as u16,
                kind: MouseEventKind::Down(MouseButton::Left),
                modifiers: KeyModifiers::NONE,
            })
        };
        click(&mut state, title);
        assert_eq!(state.card_index, 30);
        click(&mut state, title + 1);
        assert_eq!(state.card_index, 25);
        press(&mut state, KeyCode::Char('m'));
        click(&mut state, title + 2);
        assert_eq!(state.card_index, 25);
    }

    #[test]
    fn output_scrollback_is_bounded_and_holds_its_place() {
        let mut state = State::default();
        state.view = View::Logs;
        state.log_mode = LogMode::Output;
        for i in 0..1050 {
            state.push_line(&format!("{i:04} {}\x1b\u{009b}", "x".repeat(120)));
        }
        draw(&mut state, 100, 26);
        assert_eq!(state.lines.len(), 1000);
        assert!(state.lines[0].starts_with("0050"));
        let rows_per_line = state.stream_rows / 1000;
        assert!(rows_per_line >= 2);
        let tail = state.scroll;
        assert_eq!(tail, state.stream_rows - state.viewport);
        press(&mut state, KeyCode::PageUp);
        let held = state.scroll;
        assert!(held < tail);
        state.push_line("new");
        assert!(draw(&mut state, 100, 26).join("\n").contains("더 있음"));
        assert_eq!(state.scroll, held - rows_per_line);
        press(&mut state, KeyCode::Home);
        assert_eq!(state.scroll, 0);
        press(&mut state, KeyCode::End);
        state.push_line("newest");
        assert!(draw(&mut state, 100, 26).join("\n").contains("newest"));
    }

    #[test]
    fn text_helpers_respect_display_width() {
        assert_eq!(wrap("aaaa bbbb cccc", 9), vec!["aaaa bbbb", "cccc"]);
        assert_eq!(wrap("가나다라", 4), vec!["가나", "다라"]);
        assert!(wrap("x", 0).is_empty());
        for width in 21..40 {
            for row in wrap(&format!("é x {}", "나".repeat(19)), width) {
                assert!(text_width(&row) <= width, "{width}: {row:?}");
            }
        }
        assert_eq!(short_daemon("not loaded (io.a2review.daemon)"), "○ 꺼짐");
        assert_eq!(short_daemon("loaded / active (a2review.timer)"), "● 켜짐");
        assert_eq!(short_daemon("loaded / inactive (a2review.timer)"), "○ 꺼짐");
        assert_eq!(short_daemon("확인 실패: daemon error"), "확인 실패");
    }
}
