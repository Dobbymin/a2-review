# 설정

[English](configuration.md) | [한국어](configuration.ko.md) | [README](../README.ko.md)

기본 경로는 `~/.config/a2review/config.toml`입니다.

## 설정 키 한눈에 보기

| 위치 | 키와 기본값 |
| --- | --- |
| 최상위 | `policy_version` (`v1`), `gh_bin` (`gh`), `state_dir` (`~/.cache/a2review`), `poll_interval_secs` (60), `max_diff_chars` (80000), `max_rereviews_per_pr` (2), `strip_author_metadata` (true), `review_unknown` (false), 선택 항목 `allowed_reviewer_pairs`. |
| 각 `[[reviewers]]` | `id`, `adapter`, `family`, `model`, 선택 항목 `bin`, `args_template` (빈 목록), `timeout_secs` (300), `enabled` (true). 활성 프로필 중 조건에 맞는 첫 항목을 사용합니다. |
| 각 `[[repos]]` | `repo`, 선택 항목 `local_path`, `context_mode` (`diff-only`), `allowed_reviewers` (빈 목록이면 제한 없음), `allow_fork_prs` (false), `deterministic_checks` (빈 목록), 선택 항목 `review_unknown`과 `max_reviews_per_day`, `enabled` (true). |

## 설정 예제

아래 예시는 Claude와 GPT가 서로를 리뷰할 수 있도록 설정합니다. `owner/repo`는 실제 저장소로 바꾸고 본인 CLI에서 쓸 수 있는 모델 ID를 지정하세요. 전역 옵션은 **첫 TOML 테이블 앞**에 둡니다. `allowed_reviewer_pairs`를 생략하면 다른 조건을 만족하는 교차 계열 조합을 허용하고, 빈 목록이면 어떤 조합도 허용하지 않습니다. 주석에서처럼 지정하면 Claude가 구현하고 GPT가 검토하는 방향만 허용합니다.

```toml
policy_version = "v1"
gh_bin = "gh"
state_dir = "~/.cache/a2review"
poll_interval_secs = 60
max_diff_chars = 80000
max_rereviews_per_pr = 2
strip_author_metadata = true
review_unknown = false
# allowed_reviewer_pairs = [{ implementer = "claude", reviewer = "gpt" }]

[[reviewers]]
id = "codex-cli"
adapter = "codex"
family = "gpt"
model = "gpt-5-codex"
timeout_secs = 300
enabled = true

[[reviewers]]
id = "claude-code"
adapter = "claude"
family = "claude"
model = "claude-sonnet-4-5"
enabled = true

[[repos]]
repo = "owner/repo"
context_mode = "diff-only"
allow_fork_prs = false
allowed_reviewers = ["codex-cli", "claude-code"]
max_reviews_per_day = 20
enabled = true
```

**공백 검사 켜기.** 위 저장소 테이블을 아래 내용으로 **교체**하세요. 같은 저장소를 두 번 등록하지 말고, 필요한 리뷰어 허용 목록과 일일 상한은 유지하세요. macOS 또는 Linux의 시스템 Git이 필요합니다. 신뢰할 수 있는 독립된 전체 SHA-1 클론을 사용하고, 클론의 GitHub `origin`이 PR의 저장소와 같은지 확인하세요. 연결된 worktree, shallow/partial 클론, 다른 객체 저장소를 참조하는 클론은 지원하지 않습니다. 정확한 PR base와 head는 직접 동기화해야 합니다. A2Review는 fetch하지 않으며 파일을 체크아웃하지 않는 임시 worktree에서 merge base와 head를 비교합니다. PR 코드는 실행하지 않습니다. 포크 PR에는 이 모드를 쓸 수 없습니다.

```toml
[[repos]]
repo = "owner/repo"
context_mode = "worktree-readonly"
local_path = "/absolute/path/to/trusted/full-clone"
allow_fork_prs = false
deterministic_checks = ["diff-whitespace"]
```

**사용자 정의 리뷰어.** 아래와 같은 테이블을 추가하세요. 예시 인자를 받고 표준 출력으로 유효한 `ReviewVerdict`를 반환하는 신뢰할 수 있는 실행 파일을 직접 준비해야 합니다. 여기 적힌 경로는 예시입니다. 내장 명령으로 실행되지 않습니다. 사용하려면 `enabled = true`로 바꾸고 저장소의 `allowed_reviewers`를 제한한 경우 이 ID도 추가하세요. 자리표시자(`{{model}}`, `{{prompt}}`, `{{prompt_file}}`, `{{work_dir}}`)는 인자 데이터로 한 번만 치환됩니다. 셸 명령 문자열에 끼워 넣지 마세요. 같은 모델에 새 이름을 붙이지 말고 실제 모델 계열을 지정하세요.

```toml
[[reviewers]]
id = "local-qwen"
adapter = "custom"
family = { custom = "qwen" }
model = "qwen3-coder"
bin = "/absolute/path/to/trusted-review-wrapper"
args_template = ["review", "--model", "{{model}}", "--prompt-file", "{{prompt_file}}"]
timeout_secs = 300
enabled = false
```

사용자 정의 계열도 리뷰 후보로 선택할 수 있지만 현재 댓글 판독기는 내장 계열 표기를 인식합니다. 리뷰어 계열이 `qwen`으로만 표시된 댓글이 `verify`를 통과한다고 가정하지 마세요. 실제 GPT, Claude, Gemini 모델용 래퍼라면 해당 내장 계열을 지정할 수 있습니다.

**AGY(Antigravity CLI) 리뷰어.** Antigravity CLI에는 헤드리스 실행용 읽기 전용 옵션이 없고, plan 모드에서도 파일을 쓴 사례가 있습니다. 그래서 A2Review는 모든 `agy` 리뷰를 그 실행에만 적용되는 `--settings` 거부 규칙과 함께 실행합니다(`read_file(*)`, `write_file(*)`, `read_url(*)`, `execute_url(*)`, `command(*)`, `mcp(*)`). 거부 규칙은 허용 규칙과 실행 모드보다 우선합니다. 다만 설치된 `agy`가 이 규칙을 실제로 지키는지 확인한 뒤에만 사용합니다.

1. `agy-gemini` 리뷰어를 `enabled = true`로 바꿉니다.
2. `a2review doctor --smoke`를 실행합니다. 매번 새 빈 폴더에서 `agy`에게 파일을 쓰라고 두 번 지시합니다. 한 번은 그 폴더 쓰기를 허용하고(파일이 생겨야 하며, 생기지 않으면 판정할 수 없음), 한 번은 리뷰와 똑같은 인자로 실행하면서 셸 명령도 시킵니다(파일도, 명령 결과도 생기면 안 됨).
3. 통과하면 `state_dir/agy-isolation.json`에 실행 파일 경로, 크기, 수정 시각, `agy --version`, 거부 규칙을 기록합니다. `agy` 업데이트처럼 하나라도 바뀌면 다시 확인해야 하며, 그 전까지는 `isolation_unverified`로 건너뜁니다.

이 확인은 표본 검사이며 보장은 아닙니다. 확인 뒤 바뀐 `agy` 전역 설정(훅, 관리자 정책 등)은 반영하지 못합니다.
