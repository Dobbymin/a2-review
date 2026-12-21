use crate::config::{RepoConfig, ReviewerProfile};
use crate::model::{ImplDetection, ModelFamily, PrComment, PrInfo, Verdict};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::OnceLock;

pub fn strip_code_fences(text: &str) -> String {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push(line);
        }
    }
    out.join("\n")
}

pub fn extract_families_from_text(text: &str) -> BTreeSet<ModelFamily> {
    let t = text.trim().to_lowercase();
    let mut out = BTreeSet::new();
    if ["gemini", "helium", "neon", "antigravity"]
        .iter()
        .any(|k| t.contains(k))
    {
        out.insert(ModelFamily::Gemini);
    }
    if [
        "gpt", "codex", "openai", "astra", "terra", "luna", "sol", "dots",
    ]
    .iter()
    .any(|k| t.contains(k))
    {
        out.insert(ModelFamily::Gpt);
    }
    if ["claude", "sonnet", "opus", "haiku", "anthropic", "duet"]
        .iter()
        .any(|k| t.contains(k))
    {
        out.insert(ModelFamily::Claude);
    }
    out
}

fn impl_line_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:[-*]\s*)?(?:구현\s*모델|implemented[- ]by|impl[- ]model)\s*:\s*(.+?)\s*$",
        )
        .unwrap()
    })
}

fn header_field_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:[-*]\s*)?(구현\s*모델|리뷰어\s*모델|리뷰어\s*계열|검토\s*SHA|최종\s*판정|Implemented-By|Reviewer-Model|Reviewer-Family|Reviewed-SHA|Verdict)\s*:\s*(.+?)\s*$",
        )
        .unwrap()
    })
}

fn verdict_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?im)^\s*(?:[-*#>\s]*)(?:최종\s*판정|VERDICT)\s*:\s*`?(PASS|CHANGES_REQUESTED)`?\b",
        )
        .unwrap()
    })
}

pub fn detect_impl_families(pr: &PrInfo) -> ImplDetection {
    let body = strip_code_fences(&pr.body);

    // 1. Explicit header in PR body
    for line in body.lines() {
        if let Some(caps) = impl_line_re().captures(line.trim()) {
            let raw = caps[1].trim().trim_matches('`').trim().to_string();
            let fams = extract_families_from_text(&raw);
            if !fams.is_empty() {
                return ImplDetection {
                    families: fams,
                    labels: vec![raw],
                    source: "pr_body_header".to_string(),
                };
            }
        }
    }

    // 2. Explicit labels (impl:*, agent:*, model:*)
    let mut label_fams = BTreeSet::new();
    let mut label_names = Vec::new();
    for lbl in &pr.labels {
        let low = lbl.name.trim().to_lowercase();
        if let Some(rest) = low
            .strip_prefix("impl:")
            .or_else(|| low.strip_prefix("agent:"))
            .or_else(|| low.strip_prefix("model:"))
        {
            let fams = extract_families_from_text(rest);
            if !fams.is_empty() {
                label_fams.extend(fams);
                label_names.push(rest.trim().to_string());
            }
        }
    }
    if !label_fams.is_empty() {
        return ImplDetection {
            families: label_fams,
            labels: label_names,
            source: "pr_labels".to_string(),
        };
    }

    // 3. Commit trailers (Implemented-By / Co-Authored-By)
    let mut commit_fams = BTreeSet::new();
    let mut commit_labels = Vec::new();
    for c in &pr.commits {
        let full = format!("{}\n{}", c.message_headline, c.message_body);
        for line in full.lines() {
            let s = line.trim();
            if let Some(caps) = impl_line_re().captures(s) {
                let raw = caps[1].trim().trim_matches('`').trim().to_string();
                let fams = extract_families_from_text(&raw);
                if !fams.is_empty() {
                    commit_fams.extend(fams);
                    if !commit_labels.contains(&raw) {
                        commit_labels.push(raw);
                    }
                }
            } else if let Some(rest) = s
                .strip_prefix("Co-Authored-By:")
                .or_else(|| s.strip_prefix("co-authored-by:"))
            {
                let fams = extract_families_from_text(rest);
                if !fams.is_empty() {
                    commit_fams.extend(fams);
                    let clean = rest.split('<').next().unwrap_or(rest).trim().to_string();
                    if !clean.is_empty() && !commit_labels.contains(&clean) {
                        commit_labels.push(clean);
                    }
                }
            }
        }
    }
    if !commit_fams.is_empty() {
        return ImplDetection {
            families: commit_fams,
            labels: commit_labels,
            source: "commit_trailers".to_string(),
        };
    }

    // 4. Heuristic signatures in PR body
    let patterns: [(&str, ModelFamily, &str); 6] = [
        (r"(?i)claude\s*duet", ModelFamily::Claude, "Claude Duet"),
        (r"(?i)claude\s*code", ModelFamily::Claude, "Claude Code"),
        (r"(?i)\bcodex\b", ModelFamily::Gpt, "Codex"),
        (r"(?i)\bgpt\s*dots\b|\bgpt-[0-9]", ModelFamily::Gpt, "GPT"),
        (r"(?i)\bantigravity\b", ModelFamily::Gemini, "Antigravity"),
        (
            r"(?i)\bgemini\s+(?:neon|helium|pro|flash|2|3|4)",
            ModelFamily::Gemini,
            "Gemini",
        ),
    ];
    let mut sig_fams = BTreeSet::new();
    let mut sig_labels = Vec::new();
    for (pat, fam, label) in patterns {
        if Regex::new(pat).unwrap().is_match(&body) {
            sig_fams.insert(fam);
            if !sig_labels.iter().any(|l| l == label) {
                sig_labels.push(label.to_string());
            }
        }
    }
    if !sig_fams.is_empty() {
        return ImplDetection {
            families: sig_fams,
            labels: sig_labels,
            source: "pr_body_signature".to_string(),
        };
    }

    ImplDetection {
        families: BTreeSet::new(),
        labels: Vec::new(),
        source: "none".to_string(),
    }
}

pub fn select_reviewer<'a>(
    impl_families: &BTreeSet<ModelFamily>,
    repo_cfg: &RepoConfig,
    reviewers: &'a [ReviewerProfile],
) -> Option<&'a ReviewerProfile> {
    reviewers.iter().find(|r| {
        if !r.enabled {
            return false;
        }
        if !repo_cfg.allowed_reviewers.is_empty()
            && !repo_cfg.allowed_reviewers.iter().any(|id| id == &r.id)
        {
            return false;
        }
        // Strictly forbid self-family review (handles mixed PRs by picking a 3rd family)
        !impl_families.contains(&r.family)
    })
}

pub fn is_docs_only(pr: &PrInfo) -> bool {
    if pr.files.is_empty() {
        return false;
    }
    if pr.changed_files != Some(pr.files.len()) {
        return false;
    }
    pr.files
        .iter()
        .all(|f| f.path.ends_with(".md") && (f.path == "README.md" || f.path.starts_with("docs/")))
}

#[derive(Debug, Clone)]
pub struct ParsedReviewComment {
    pub sha: String,
    pub impl_families: BTreeSet<ModelFamily>,
    pub reviewer_families: BTreeSet<ModelFamily>,
    pub verdict: Verdict,
}

pub fn parse_review_header(body: &str) -> Option<ParsedReviewComment> {
    let mut lines = body.lines().skip_while(|l| l.trim().is_empty());
    let mut sha = None;
    let mut impl_raw = None;
    let mut reviewer_raw = None;
    let mut reviewer_family_raw = None;
    let mut verdict = None;

    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        let Some(caps) = header_field_re().captures(trimmed) else {
            if sha.is_none() && impl_raw.is_none() && reviewer_raw.is_none() && verdict.is_none() {
                return None;
            }
            break;
        };
        let key = caps[1].to_lowercase().replace(' ', "");
        let val = caps[2].trim().trim_matches('`').trim().to_string();
        match key.as_str() {
            "구현모델" | "implemented-by" => impl_raw = Some(val),
            "리뷰어모델" | "reviewer-model" => reviewer_raw = Some(val),
            "리뷰어계열" | "reviewer-family" => reviewer_family_raw = Some(val),
            "검토sha" | "reviewed-sha" => sha = Some(val.to_lowercase()),
            "최종판정" | "verdict" => {
                verdict = match val.to_uppercase().as_str() {
                    "PASS" => Some(Verdict::Pass),
                    "CHANGES_REQUESTED" => Some(Verdict::ChangesRequested),
                    _ => return None,
                };
            }
            _ => {}
        }
    }

    let sha = sha?;
    if sha.len() != 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let impl_families = extract_families_from_text(&impl_raw?);
    let rev_source = reviewer_family_raw.or(reviewer_raw)?;
    let reviewer_families = extract_families_from_text(&rev_source);
    let verdict = verdict?;

    Some(ParsedReviewComment {
        sha,
        impl_families,
        reviewer_families,
        verdict,
    })
}

pub fn count_distinct_reviewed_shas(comments: &[PrComment]) -> usize {
    comments
        .iter()
        .filter_map(|c| parse_review_header(&c.body))
        .map(|p| p.sha)
        .collect::<BTreeSet<_>>()
        .len()
}

pub fn has_valid_cross_review_for_sha(comments: &[PrComment], head_sha: &str) -> Option<Verdict> {
    let head = head_sha.to_lowercase();
    let mut latest = None;
    for c in comments {
        if let Some(parsed) = parse_review_header(&c.body) {
            if parsed.sha != head {
                continue;
            }
            // Cross-model check: reviewer family must be known and disjoint from impl families
            let disjoint = !parsed.reviewer_families.is_empty()
                && parsed.reviewer_families.is_disjoint(&parsed.impl_families);
            if disjoint {
                latest = Some(parsed.verdict);
            }
        }
    }
    latest
}

pub fn extract_verdict_and_body(raw_output: &str) -> Option<(Verdict, String)> {
    let text = raw_output.trim();
    if text.is_empty() {
        return None;
    }
    let caps = verdict_re().captures(text)?;
    let verdict = match caps[1].to_uppercase().as_str() {
        "PASS" => Verdict::Pass,
        "CHANGES_REQUESTED" => Verdict::ChangesRequested,
        _ => return None,
    };

    let mut body_lines = Vec::new();
    let mut skipping_header = true;
    for line in text.lines() {
        let s = line.trim();
        if skipping_header && (s.is_empty() || header_field_re().is_match(s)) {
            continue;
        }
        skipping_header = false;
        body_lines.push(line);
    }
    let body = body_lines.join("\n").trim().to_string();
    Some((
        verdict,
        if body.is_empty() {
            text.to_string()
        } else {
            body
        },
    ))
}

pub fn format_review_comment(
    impl_label: &str,
    reviewer: &ReviewerProfile,
    head_sha: &str,
    verdict: Verdict,
    body: &str,
) -> String {
    format!(
        "Implemented-By: {impl_label}\n\
         Reviewer-Model: {} ({})\n\
         Reviewer-Family: {}\n\
         Reviewed-SHA: {head_sha}\n\
         Verdict: {verdict}\n\n\
         <!-- a2review:sha={head_sha};reviewer={} -->\n\
         {}\n",
        reviewer.model,
        reviewer.id,
        reviewer.family,
        reviewer.id,
        body.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdapterKind;
    use crate::model::{PrCommit, PrFile, PrLabel};

    fn sample_pr() -> PrInfo {
        PrInfo {
            number: 42,
            title: "feat: test".into(),
            body: String::new(),
            is_draft: false,
            is_cross_repository: false,
            head_ref_oid: "a".repeat(40),
            head_ref_name: "feat/42".into(),
            base_ref_name: "main".into(),
            changed_files: Some(1),
            labels: vec![],
            files: vec![PrFile {
                path: "src/main.rs".into(),
            }],
            comments: vec![],
            commits: vec![],
        }
    }

    #[test]
    fn detects_mixed_pr_and_selects_third_family() {
        let mut pr = sample_pr();
        pr.commits = vec![
            PrCommit {
                message_headline: "feat: part 1".into(),
                message_body: "Co-Authored-By: Claude Sonnet <noreply@anthropic.com>".into(),
            },
            PrCommit {
                message_headline: "feat: part 2".into(),
                message_body: "Co-Authored-By: Codex <noreply@openai.com>".into(),
            },
        ];
        let det = detect_impl_families(&pr);
        assert!(det.families.contains(&ModelFamily::Claude));
        assert!(det.families.contains(&ModelFamily::Gpt));
        assert!(!det.families.contains(&ModelFamily::Gemini));

        let reviewers = vec![
            ReviewerProfile {
                id: "claude".into(),
                adapter: AdapterKind::Claude,
                family: ModelFamily::Claude,
                model: "claude-sonnet-4-5".into(),
                bin: None,
                args_template: vec![],
                timeout_secs: 60,
                enabled: true,
            },
            ReviewerProfile {
                id: "codex".into(),
                adapter: AdapterKind::Codex,
                family: ModelFamily::Gpt,
                model: "gpt-5-codex".into(),
                bin: None,
                args_template: vec![],
                timeout_secs: 60,
                enabled: true,
            },
            ReviewerProfile {
                id: "agy-gemini".into(),
                adapter: AdapterKind::Agy,
                family: ModelFamily::Gemini,
                model: "gemini-4-neon-medium".into(),
                bin: None,
                args_template: vec![],
                timeout_secs: 60,
                enabled: true,
            },
        ];
        let repo_cfg = RepoConfig {
            repo: "owner/repo".into(),
            local_path: None,
            context_mode: crate::model::ContextMode::DiffOnly,
            allowed_reviewers: vec![],
            allow_fork_prs: false,
            review_unknown: None,
            max_reviews_per_day: None,
            enabled: true,
        };
        let picked = select_reviewer(&det.families, &repo_cfg, &reviewers).unwrap();
        assert_eq!(picked.id, "agy-gemini");
    }

    #[test]
    fn ignores_header_inside_code_fence() {
        let mut pr = sample_pr();
        pr.body = "Example:\n```\nImplemented-By: Claude Code\n```\n".into();
        let det = detect_impl_families(&pr);
        assert!(det.families.is_empty());
    }

    #[test]
    fn parses_formatted_comment_and_verifies_disjoint_family() {
        let rev = ReviewerProfile {
            id: "agy-gemini".into(),
            adapter: AdapterKind::Agy,
            family: ModelFamily::Gemini,
            model: "gemini-4-neon-medium".into(),
            bin: None,
            args_template: vec![],
            timeout_secs: 60,
            enabled: true,
        };
        let sha = "1234567890abcdef1234567890abcdef12345678";
        let comment = format_review_comment("Claude Code", &rev, sha, Verdict::Pass, "LGTM");
        let v = has_valid_cross_review_for_sha(
            &[PrComment {
                body: comment,
                author: None,
            }],
            sha,
        );
        assert_eq!(v, Some(Verdict::Pass));
    }

    #[test]
    fn rejects_same_family_self_review() {
        let rev = ReviewerProfile {
            id: "agy-claude".into(),
            adapter: AdapterKind::Agy,
            family: ModelFamily::Claude,
            model: "claude-opus-5-5".into(),
            bin: None,
            args_template: vec![],
            timeout_secs: 60,
            enabled: true,
        };
        let sha = "1234567890abcdef1234567890abcdef12345678";
        let comment = format_review_comment("Claude Code", &rev, sha, Verdict::Pass, "LGTM");
        let v = has_valid_cross_review_for_sha(
            &[PrComment {
                body: comment,
                author: None,
            }],
            sha,
        );
        assert_eq!(v, None);
    }

    #[test]
    fn detects_label_and_docs_only() {
        let mut pr = sample_pr();
        pr.labels = vec![PrLabel {
            name: "impl:gpt".into(),
        }];
        let det = detect_impl_families(&pr);
        assert!(det.families.contains(&ModelFamily::Gpt));

        pr.files = vec![PrFile {
            path: "docs/guide.md".into(),
        }];
        assert!(is_docs_only(&pr));
    }
}
