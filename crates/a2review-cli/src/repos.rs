use a2review_core::config::{
    Config, NewRepo, RepoConfig, add_repos, is_repo_slug, remove_repo, set_repo_context,
    set_repo_enabled,
};
use a2review_core::github::GhClient;
use a2review_core::model::ContextMode;
use clap::{Subcommand, ValueEnum};
use dialoguer::{Confirm, Input, MultiSelect, Select, console::Term};
use std::fmt::Display;
use std::io;
use std::path::{Path, PathBuf};

const ENABLE_NOTICE: &str = "자동 리뷰가 켜져 있으면 다음 점검부터 이 저장소의 PR diff를 설정된 리뷰어에게 보내고 결과를 GitHub에 올립니다.";

#[derive(Subcommand)]
pub(crate) enum RepoAction {
    /// List connected repositories
    List,
    /// Connect a repository, or open the repository picker
    Add {
        /// Repository in owner/repo form
        repo: Option<String>,
        /// Review context (default: diff-only)
        #[arg(long, value_enum, requires = "repo")]
        context_mode: Option<RepoMode>,
        /// Absolute local checkout path for worktree-readonly (~/... is also accepted)
        #[arg(long, requires = "repo")]
        local_path: Option<PathBuf>,
    },
    /// Remove a connected repository
    Remove { repo: String },
    /// Enable reviews for a connected repository
    Enable { repo: String },
    /// Disable reviews for a connected repository
    Disable { repo: String },
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum RepoMode {
    DiffOnly,
    WorktreeReadonly,
}

impl From<RepoMode> for ContextMode {
    fn from(mode: RepoMode) -> Self {
        match mode {
            RepoMode::DiffOnly => ContextMode::DiffOnly,
            RepoMode::WorktreeReadonly => ContextMode::WorktreeReadonly,
        }
    }
}

fn load_repos(path: &Path) -> Result<Vec<RepoConfig>, String> {
    Ok(Config::load_optional(path)
        .map_err(|e| e.to_string())?
        .map_or_else(Vec::new, |cfg| cfg.repos))
}

/// Treat terminal cancellation as Back, and distinguish a non-TTY from a
/// prompt that actually failed. Some dialoguer prompts hide the cursor before
/// reading a key and return early on I/O errors without showing it again.
fn prompt_result<T>(
    result: dialoguer::Result<Option<T>>,
    action: &str,
) -> Result<Option<T>, String> {
    let error = match result {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let error = io::Error::from(error);
    let term = Term::stderr();
    if term.is_term() {
        let _ = term.show_cursor();
        let _ = term.flush();
    }
    match error.kind() {
        io::ErrorKind::Interrupted => Ok(None),
        io::ErrorKind::NotConnected => Err(
            "Repository prompts need an interactive terminal; see `a2review repo --help` for direct commands."
                .into(),
        ),
        _ => Err(format!("Could not {action}: {error}")),
    }
}

fn choose<T: Display>(prompt: &str, items: &[T]) -> Result<Option<usize>, String> {
    prompt_result(
        Select::new()
            .with_prompt(prompt)
            .items(items)
            .max_length(12)
            .default(0)
            .interact_opt(),
        "read repository selection",
    )
}

fn repo_state(repo: &RepoConfig) -> &'static str {
    if repo.enabled { "enabled" } else { "disabled" }
}

fn context_label(mode: ContextMode) -> &'static str {
    match mode {
        ContextMode::DiffOnly => "diff-only",
        ContextMode::WorktreeReadonly => "worktree-readonly",
    }
}

fn repo_label(repo: &RepoConfig, state: &str) -> String {
    let mut label = format!(
        "{} [{}] {}",
        repo.repo,
        state,
        context_label(repo.context_mode)
    );
    if let Some(path) = &repo.local_path {
        label.push_str("   ");
        label.push_str(&path.display().to_string());
    }
    label
}

fn show_repos(repos: &[RepoConfig]) {
    if repos.is_empty() {
        println!("No repositories connected. Run `a2review repo add` to get started.");
    } else {
        for repo in repos {
            println!("{}", repo_label(repo, repo_state(repo)));
        }
    }
}

fn save_repos(path: &Path, repos: &[NewRepo<'_>]) -> Result<(), String> {
    let count = add_repos(path, repos).map_err(|e| e.to_string())?;
    if count == 0 {
        println!("Already connected; no changes made.");
    } else {
        let noun = if count == 1 {
            "repository"
        } else {
            "repositories"
        };
        println!("Connected {count} {noun} in {}.", path.display());
    }
    Ok(())
}

fn change_enabled(path: &Path, repo: &str, enabled: bool) -> Result<(), String> {
    let changed = set_repo_enabled(path, repo, enabled).map_err(|e| e.to_string())?;
    let state = if enabled { "enabled" } else { "disabled" };
    if changed {
        println!("{repo}: {state}.");
    } else {
        println!("{repo}: already {state}.");
    }
    Ok(())
}

fn remove(path: &Path, repo: &str) -> Result<(), String> {
    if remove_repo(path, repo).map_err(|e| e.to_string())? {
        println!("Removed {repo}.");
    } else {
        println!("{repo} is not connected.");
    }
    Ok(())
}

/// Connection changes configuration only. Manual additions don't need GitHub CLI/auth.
pub(crate) fn run(path: &Path, action: RepoAction) -> Result<(), String> {
    match action {
        RepoAction::List => show_repos(&load_repos(path)?),
        RepoAction::Add {
            repo: Some(repo),
            context_mode,
            local_path,
        } => {
            let mode = context_mode.unwrap_or(RepoMode::DiffOnly).into();
            match (mode, local_path.is_some()) {
                (ContextMode::WorktreeReadonly, false) => {
                    return Err("--context-mode worktree-readonly requires --local-path".into());
                }
                (ContextMode::DiffOnly, true) => {
                    return Err("--local-path requires --context-mode worktree-readonly".into());
                }
                _ => {}
            }
            save_repos(
                path,
                &[NewRepo {
                    repo: &repo,
                    context_mode: mode,
                    local_path: local_path.as_deref(),
                }],
            )?;
        }
        RepoAction::Add { repo: None, .. } => {
            let cfg = Config::load_optional(path).map_err(|e| e.to_string())?;
            let gh = GhClient::new(cfg.as_ref().map_or("gh", |c| c.gh_bin.as_str()));
            add_interactively(path, &gh)?;
        }
        RepoAction::Remove { repo } => remove(path, &repo)?,
        RepoAction::Enable { repo } => change_enabled(path, &repo, true)?,
        RepoAction::Disable { repo } => change_enabled(path, &repo, false)?,
    }
    Ok(())
}

fn filter_repos(discovered: &[String], connected: &[RepoConfig], keyword: &str) -> Vec<String> {
    let keyword = keyword.trim().to_ascii_lowercase();
    discovered
        .iter()
        .filter(|slug| {
            (keyword.is_empty() || slug.to_ascii_lowercase().contains(&keyword))
                && !connected
                    .iter()
                    .any(|repo| repo.repo.eq_ignore_ascii_case(slug))
        })
        .cloned()
        .collect()
}

fn manual_repo() -> Result<Option<String>, String> {
    let input = Input::<String>::new()
        .with_prompt("owner/repo (빈칸으로 Enter: 취소)")
        .allow_empty(true)
        .validate_with(|value: &String| {
            if value.trim().is_empty() || is_repo_slug(value.trim()) {
                Ok(())
            } else {
                Err("URL이 아니라 owner/repo 형식으로 입력하세요.")
            }
        });
    let Some(value) = prompt_result(input.interact_text().map(Some), "read repository name")?
    else {
        return Ok(None);
    };
    let slug = value.trim();
    Ok((!slug.is_empty()).then(|| slug.to_owned()))
}

fn discover_repos(discovered: &[String], connected: &[RepoConfig]) -> Result<Vec<String>, String> {
    if filter_repos(discovered, connected, "").is_empty() {
        println!("새로 연결할 저장소를 찾지 못했습니다. owner/repo를 직접 입력할 수 있습니다.");
        return Ok(Vec::new());
    }

    loop {
        let input = Input::<String>::new()
            .with_prompt("저장소 검색어 (Enter: 전체)")
            .allow_empty(true);
        let Some(keyword) = prompt_result(input.interact_text().map(Some), "read search keyword")?
        else {
            return Ok(Vec::new());
        };
        let candidates = filter_repos(discovered, connected, &keyword);
        if candidates.is_empty() {
            println!("일치하는 저장소가 없습니다.");
            if choose("다시 검색할까요?", &["다른 검색어", "뒤로"])? == Some(0) {
                continue;
            }
            return Ok(Vec::new());
        }
        let picker = MultiSelect::new()
            .with_prompt("↑/↓ 이동 · Space 선택 · Enter 추가 · Esc 뒤로")
            .items(&candidates)
            .max_length(12);
        let selected =
            prompt_result(picker.interact_opt(), "read repository selection")?.unwrap_or_default();
        return Ok(selected
            .into_iter()
            .map(|index| candidates[index].clone())
            .collect());
    }
}

pub(crate) fn add_interactively(path: &Path, gh: &GhClient) -> Result<(), String> {
    let connected = load_repos(path)?;
    println!("연결한 저장소는 바로 켜집니다. {ENABLE_NOTICE}");
    let mut discovered = None;
    loop {
        let selected = match choose(
            "저장소 연결",
            &["GitHub에서 검색", "owner/repo 직접 입력", "뒤로"],
        )? {
            Some(0) => {
                if discovered.is_none() {
                    match gh.repositories() {
                        Ok(repos) => discovered = Some(repos),
                        Err(err) => {
                            eprintln!(
                                "GitHub 저장소 목록을 읽지 못했습니다: {err}. owner/repo를 직접 입력할 수 있습니다."
                            );
                            continue;
                        }
                    }
                }
                discover_repos(discovered.as_deref().unwrap_or_default(), &connected)?
            }
            Some(1) => manual_repo()?.into_iter().collect(),
            _ => return Ok(()),
        };
        if !selected.is_empty() {
            let new_repos: Vec<_> = selected
                .iter()
                .map(|repo| NewRepo {
                    repo,
                    context_mode: ContextMode::DiffOnly,
                    local_path: None,
                })
                .collect();
            let count = add_repos(path, &new_repos).map_err(|e| e.to_string())?;
            if count == 0 {
                println!("이미 연결된 저장소입니다.");
            } else {
                println!("저장소 {count}개를 연결했습니다.");
            }
            return Ok(());
        }
    }
}

fn checkout_path(entered: &str) -> Option<PathBuf> {
    let trimmed = entered.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn edit_context(path: &Path, repo: &RepoConfig) -> Result<(), String> {
    // Start at the current mode so pressing Enter doesn't expand access.
    let picker = Select::new()
        .with_prompt(format!("{}의 리뷰 방식", repo.repo))
        .items(["diff-only", "worktree-readonly"])
        .default(usize::from(
            repo.context_mode == ContextMode::WorktreeReadonly,
        ));
    let Some(index) = prompt_result(picker.interact_opt(), "read review context")? else {
        return Ok(());
    };

    let (context_mode, local_path) = if index == 1 {
        let input = Input::<String>::new()
            .with_prompt("로컬 저장소 경로 (절대 경로나 ~/..., 빈칸으로 Enter: 취소)")
            .allow_empty(true);
        let input = match repo.local_path.as_ref().and_then(|p| p.to_str()) {
            Some(existing) => input.with_initial_text(existing.to_owned()),
            None => input,
        };
        let Some(entered) = prompt_result(input.interact_text().map(Some), "read checkout path")?
        else {
            return Ok(());
        };
        let Some(local_path) = checkout_path(&entered) else {
            return Ok(());
        };
        (ContextMode::WorktreeReadonly, Some(local_path))
    } else {
        (ContextMode::DiffOnly, None)
    };

    let changed = set_repo_context(
        path,
        NewRepo {
            repo: &repo.repo,
            context_mode,
            local_path: local_path.as_deref(),
        },
    )
    .map_err(|e| e.to_string())?;
    if changed {
        println!(
            "{}의 리뷰 방식을 {}로 바꿨습니다.",
            repo.repo,
            context_label(context_mode)
        );
    } else {
        println!("{}의 리뷰 방식은 그대로입니다.", repo.repo);
    }
    Ok(())
}

pub(crate) fn manage(path: &Path) -> Result<(), String> {
    let cfg = Config::load_optional(path).map_err(|e| e.to_string())?;
    let repos = cfg.as_ref().map_or(&[][..], |cfg| cfg.repos.as_slice());
    let labels: Vec<_> = repos
        .iter()
        .map(|r| repo_label(r, if r.enabled { "켜짐" } else { "꺼짐" }))
        .collect();
    for label in &labels {
        println!("{label}");
    }
    let Some(action) = choose(
        "연결된 저장소 관리",
        &[
            "저장소 추가",
            "저장소 삭제",
            "켜기·끄기",
            "리뷰 방식 바꾸기",
            "뒤로",
        ],
    )?
    else {
        return Ok(());
    };

    if action == 0 {
        let gh = GhClient::new(cfg.as_ref().map_or("gh", |cfg| cfg.gh_bin.as_str()));
        return add_interactively(path, &gh);
    }
    if action == 4 {
        return Ok(());
    }
    if repos.is_empty() {
        println!("먼저 저장소를 연결하세요.");
        return Ok(());
    }

    let Some(index) = choose("저장소 선택", &labels)? else {
        return Ok(());
    };
    let repo = &repos[index];
    match action {
        1 => {
            let confirm = Confirm::new()
                .with_prompt(format!("{}를 A2Review에서 삭제할까요?", repo.repo))
                .default(false);
            if prompt_result(confirm.interact_opt(), "confirm repository removal")? == Some(true) {
                remove_repo(path, &repo.repo).map_err(|e| e.to_string())?;
                println!("{}를 삭제했습니다.", repo.repo);
            }
        }
        2 if repo.enabled => {
            set_repo_enabled(path, &repo.repo, false).map_err(|e| e.to_string())?;
            println!("{}의 리뷰를 껐습니다.", repo.repo);
        }
        2 => {
            println!("{ENABLE_NOTICE}");
            let confirm = Confirm::new()
                .with_prompt(format!("{}의 리뷰를 켤까요?", repo.repo))
                .default(false);
            if prompt_result(confirm.interact_opt(), "confirm review activation")? == Some(true) {
                set_repo_enabled(path, &repo.repo, true).map_err(|e| e.to_string())?;
                println!("{}의 리뷰를 켰습니다.", repo.repo);
            }
        }
        3 => edit_context(path, repo)?,
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_prompt_cancels_and_other_errors_remain_actionable() {
        let selection = |kind| {
            prompt_result::<usize>(Err(io::Error::new(kind, "fixture").into()), "select a repo")
        };
        assert_eq!(selection(io::ErrorKind::Interrupted).unwrap(), None);
        assert!(
            selection(io::ErrorKind::NotConnected)
                .unwrap_err()
                .contains("interactive terminal")
        );
        assert_eq!(
            selection(io::ErrorKind::BrokenPipe).unwrap_err(),
            "Could not select a repo: fixture"
        );
        assert_eq!(
            prompt_result(Ok(Some(1)), "select a repo").unwrap(),
            Some(1)
        );
    }

    #[test]
    fn checkout_paths_trim_only_surrounding_whitespace() {
        assert_eq!(checkout_path("  \t "), None);
        assert_eq!(
            checkout_path("  /home/demo/local checkout/프로젝트  "),
            Some(PathBuf::from("/home/demo/local checkout/프로젝트"))
        );
        assert_eq!(checkout_path(" ~/code "), Some(PathBuf::from("~/code")));
    }

    #[test]
    fn discovery_filters_in_original_order_and_excludes_connected_repos_case_insensitively() {
        let discovered =
            ["ORG/api-private", "octo/notes", "org/api-tools", "org/web"].map(String::from);
        let connected = [RepoConfig {
            repo: "org/API-private".into(),
            local_path: None,
            context_mode: ContextMode::DiffOnly,
            allowed_reviewers: Vec::new(),
            deterministic_checks: vec![],
            allow_fork_prs: false,
            review_unknown: None,
            max_reviews_per_day: None,
            enabled: false,
        }];
        assert_eq!(
            filter_repos(&discovered, &connected, " API "),
            ["org/api-tools"]
        );
        assert_eq!(
            filter_repos(&discovered, &connected, "octo/"),
            ["octo/notes"]
        );
        assert!(filter_repos(&discovered, &connected, "none").is_empty());
    }
}
