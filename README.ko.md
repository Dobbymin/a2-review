# A2Review

[English](README.md) | [한국어](README.ko.md)

**Auto to Review & AI to Review.** 코딩 에이전트가 GitHub PR을 열면 A2Review는 어떤 모델 계열이 구현에 참여했는지 확인합니다. 다른 계열의 리뷰어에게 diff를 보내고, 리뷰 결과는 PR 댓글로 남깁니다. 병합 전에는 `a2review verify`로 검토 기록을 확인할 수 있습니다. A2Review가 GitHub에서 PR을 승인하거나 병합하지는 않습니다.

## 왜 A2Review인가?

1. **같은 계열은 비슷한 문제를 놓칠 수 있습니다(계열 편향).** CLI를 바꿔도 같은 모델을 쓸 수 있습니다. 그래서 실행 파일명이 아니라 설정과 태그에 적힌 계열을 비교합니다. `Claude + Codex`가 구현했다면 Claude와 GPT 계열은 모두 리뷰 후보에서 빠집니다.
2. **구현자의 판단에 끌리는 리뷰.** 구현자가 확신을 담아 쓴 요약을 먼저 읽으면 리뷰어도 그 결론을 그대로 받아들일 수 있습니다. A2Review는 요약 대신 diff를 전달하고 무엇이 잘못될 수 있는지 묻습니다. 리뷰어가 `PASS`를 내릴 때는 확인한 위험을 적어야 합니다.
3. **어느 커밋을 검토했는지 남아야 합니다.** “검토 완료”만으로는 어느 커밋을 봤는지 알 수 없습니다. 판정을 PR head와 함께 기록하고 게시 직전에 head를 다시 확인합니다. worktree 모드에서는 base 커밋까지 일치해야 합니다. head가 바뀌면 새 커밋의 검토 기록이 필요합니다.

이런 문제를 줄이려고 만든 도구입니다. 같은 계열이라고 항상 놓치는 것도 아니고, 제공사가 다르다고 독립성이 보장되는 것도 아닙니다. [아래 연구](#참고-문헌)는 A2Review의 결함 검출률을 측정한 자료가 아닙니다.

## 현재 main에 구현된 기능

| 기능 | 동작 |
| --- | --- |
| 리뷰어 선택 | 활성 프로필 중 조건을 만족하는 첫 번째 리뷰어를 고릅니다. 리뷰어는 감지된 **모든** 구현 계열과 달라야 합니다. 저장소별 허용 목록에 있어야 하고 `allowed_reviewer_pairs`에서 구현 → 리뷰 방향까지 허용해야 합니다. 같은 계열 후보만 남으면 `same_family_blocked`로 차단합니다. 허용하지 않은 조합으로 우회하지 않습니다. |
| 리뷰 입력 | 기본값 `strip_author_metadata = true`는 제목에 작성 모델을 별도 줄로 적었다면 그 줄을 가립니다. 설정과 무관하게 PR 본문, 작성자, 라벨, 커밋 메시지, 댓글, 구현 모델 헤더는 프롬프트에 넣지 않습니다. 제목, 브랜치, 경로, diff, 검사 결과는 남으므로 코드만으로도 작성자를 짐작할 수 있습니다. 게시되는 댓글에는 구현 모델 헤더가 남습니다. |
| 모델 호출 전 검사 | 저장소별로 `deterministic_checks = ["diff-whitespace"]`를 켜면 고정된 Git diff의 공백 오류를 먼저 확인합니다. 실패하면 모델을 호출하지 않습니다(`deterministic_failed`). 검사를 설정하지 않았거나 일반 드라이런을 하면 검사 결과는 `SKIPPED`입니다. 비교에는 성공했지만 diff가 비어 있으면 검사와 모델 호출을 모두 건너뜁니다. |
| 모델 판정 | 하나의 구조화된 `ReviewVerdict`를 받습니다. `PASS`에는 확인한 위험이 하나 이상 있어야 하고 지적 사항은 없어야 합니다. `CHANGES_REQUESTED`에는 심각도, 분류, 검토한 diff 안의 파일, 줄 범위, 근거, 재현 상황, 필요한 수정을 갖춘 지적이 하나 이상 필요합니다. 형식 오류는 승인이 아니라 실패입니다. |
| 사람에게 넘기는 조건 | 첫 리뷰를 1회 진행한 뒤 `max_rereviews_per_pr`만큼 다시 검토할 수 있습니다(기본 2회). 상한을 넘거나 중단된 모델 검토 기록이 발견되면 `needs_human`으로 전환합니다. 검사 실패 알림과 사람의 확인이 필요하다는 알림을 합쳐 head SHA당 최대 한 번만 알립니다. 게시 성공 여부가 불명확해도 자동 재전송하지 않으며, 안내 댓글은 판정이 아닙니다. |
| 실행 방식 | PR 하나를 리뷰하거나 터미널에서 감시할 수 있습니다. 필요하면 OS 데몬으로 백그라운드에서 실행할 수도 있습니다. 내장 어댑터는 `claude`, `codex`, `gemini`이며 사용자 정의 어댑터도 지원합니다. `agy`는 현재 도구 차단 기반 읽기 전용 격리를 검증할 수 없어 기본 비활성화·실행 차단(`isolation_unverified`)되며, 다른 적격 교차 계열 리뷰어로 폴백합니다. |

### 구현 범위와 남은 과제

현재 제공하는 결정적 검사는 `diff-whitespace` 하나입니다. 테스트, 린트, 스키마 검사는 임의로 실행할 수 없으니 CI에서 계속 돌리세요. 계열명과 리뷰 헤더는 사용자가 적은 정보이지 신원 인증이 아닙니다. 메타데이터 일부를 가려도 익명이 보장되지 않고, 형식이 맞는 지적도 틀릴 수 있습니다. 영향이 큰 변경에는 별도 테스트와 사람의 판단이 필요합니다.

### 개인정보와 신뢰 범위

- 기본 `diff-only`는 PR 파일을 체크아웃하지 않고 `gh`로 diff를 읽습니다. 큰 diff는 `max_diff_chars`에서 잘릴 수 있습니다. `PASS`여도 잘린 부분까지 검토한 것은 아닙니다. 포크 PR은 명시적으로 허용하지 않는 한 차단합니다.
- 실제 리뷰를 실행하면 설정한 어댑터로 PR 내용을 보냅니다. 어댑터는 이 내용을 모델 제공사에 전송할 수 있습니다. 두 컨텍스트 모드 모두 빈 디렉터리에서 리뷰어를 시작하고 자식 프로세스 환경에서 `GH_TOKEN`과 `GITHUB_TOKEN`을 제거합니다. **두 모드 모두 OS 샌드박스가 아닙니다.** 프로세스가 다른 자격 증명과 파일에 접근할 수 있으므로 신뢰하는 어댑터와 최소 권한 계정을 쓰세요.
- 결과는 PR 댓글이지 GitHub 필수 상태 검사가 아닙니다. 작성자 신뢰와 병합 조건은 저장소 정책으로 강제하세요. 일반적인 diff-only `verify`는 헤더, 계열, 현재 head를 확인할 뿐 댓글 작성자까지 인증하지 않습니다. 문서 전용 예외와 차단 해제 조건은 아래 검증 설명을 참고하세요.

## 사용 방법

### 1. 사전 준비 및 빌드

- [GitHub CLI (`gh`)](https://cli.github.com/) **2.81 이상**
- 최신 안정 Rust 툴체인(Edition 2024). 실리뷰는 macOS 또는 Linux에서 실행합니다.
- 실리뷰에는 태그에 적힌 구현 모델과 **다른 계열**을 실제로 호출할 수 있는 신뢰된 CLI가 필요합니다(`claude`, `codex`, `gemini` 또는 사용자 정의 CLI). `agy`는 현재 도구 차단 기반 읽기 전용 격리를 검증할 수 없어 차단되므로, `~/.config/a2review/config.toml`에서 다른 적격 CLI(예: Gemini 계열은 `gemini-cli`)를 `enabled = true`로 직접 활성화하세요. 리뷰를 실행하는 컴퓨터에 구현자의 CLI까지 설치할 필요는 없습니다.

```bash
git clone https://github.com/Dobbymin/a2-review.git
cd a2-review
cargo build --release --locked
./target/release/a2review
```

`PATH`에 설치해 전역 명령으로 사용하려면:

```bash
cargo install --locked --path crates/a2review-cli
# PATH에 설치됐는지 확인:
a2review --help
```

### 2. 첫 실행 및 대화형 TUI 대시보드

터미널에서 `a2review`를 실행하면 전체 화면 대시보드가 열립니다.

- 첫 실행 시 `gh` 브라우저 로그인을 안내하고, 활성 `github.com` 계정의 저장소를 검색하고 여러 개를 골라 연결할 수 있습니다. 키워드로 찾고 방향키로 이동하세요. `Space`로 선택하고 `Enter`로 저장합니다. `owner/repo`를 직접 입력해도 됩니다.
- 선택을 완료하면 `~/.config/a2review/config.toml`이 생성되며, 저장소 선택을 취소하면 이 설정 파일은 생성되지 않습니다.
- 새로 연결된 저장소는 기본적으로 **`diff-only`** 컨텍스트를 사용합니다. 저장소를 연결해도 리뷰어가 즉시 시작되지는 않지만, **이미 실행 중인 데몬**은 다음 폴링에서 해당 저장소의 PR을 검토할 수 있습니다. 비공개 저장소를 켜기 전에 어떤 리뷰어 CLI가 활성화돼 있는지 확인하고 **Dry-run Check**로 미리 점검하세요.

#### 대시보드 조작 키

| 키 / 입력 | 동작 |
| --- | --- |
| `1` / `2` / `3` | 탭 전환: **1 Repos**, **2 Stream**, **3 Menu** |
| `Enter` / `Space` | **Repos**에서 선택한 저장소 켜기 또는 끄기, **Menu**에서 선택한 항목 실행 |
| `j` / `k` 또는 방향키 | 항목 이동 / 스크롤 |
| `Ctrl-d` / `Ctrl-u` | 12줄 아래 / 위로 스크롤 |
| `g` / `G` | 맨 위 / 맨 아래로 이동 |
| `m` | 터미널 텍스트 복사를 위해 마우스 캡처 해제 |
| `Esc` / `s` | 실행 중인 포그라운드 스트림 중지 |
| `q` | 종료 및 터미널 복구 |

- 탭을 바꿔도 스트림은 계속 실행됩니다. 최근 1,000줄은 메모리에 남습니다.
- 기존 줄 기반 메뉴를 쓰려면 `a2review --plain`으로 실행하세요. 스트림을 리다이렉트했거나 CI, `TERM=dumb` 환경이면 자동으로 이 메뉴를 씁니다.
- `NO_COLOR=1`은 대시보드를 유지하되 색상과 강조를 끕니다.
- `a2review --json`은 `a2review status --json`의 단축 실행입니다.
- **중단 동작 (macOS/Linux):** `Ctrl+C`는 포그라운드 작업을 중지하거나 백그라운드 로그 스트림 연결만 해제하며, **설치된 데몬은 중지하지 않습니다.** 데몬을 중지하고 등록을 해제하려면 메뉴의 **Daemon Stop** 또는 `a2review daemon uninstall`을 사용하세요.

### 3. 인증 및 저장소 관리

GitHub 인증은 `gh`가 전담하며, A2Review는 GitHub 토큰을 요청하거나 저장하거나 출력하지 않습니다.

```bash
# GitHub 인증 (gh 위임)
a2review auth status               # 활성 계정 표시 (미인증 시 0이 아닌 종료 코드)
a2review auth login                # gh 브라우저 로그인
a2review auth logout               # gh 로그아웃 (다른 gh 클라이언트에도 영향)

# 저장소 관리 (무관한 TOML 설정과 주석 보존)
a2review repo list
a2review repo add                  # 대화형 검색 및 다중 선택
a2review repo add owner/repo       # 수동 추가 (gh 로그인 불필요)
a2review repo disable owner/repo
a2review repo enable owner/repo
a2review repo remove owner/repo
```

**새 저장소를 추가할 때** 고정된 로컬 Git diff를 사용하려면 아래처럼 지정하세요. 기존 저장소는 **저장소 관리 → Change review context**에서 바꿀 수 있습니다.

```bash
a2review repo add owner/repo \
  --context-mode worktree-readonly \
  --local-path "/absolute/path/to/checkout"
```

초기 설정 파일만 만들려면 아래 명령을 실행하세요.

```bash
a2review init --repo owner/repo
```

다른 경로의 설정 파일을 사용하려면 모든 명령에 `--config /path/to/config.toml`을 지정하세요.

### 4. PR에 구현 모델 표시하기

A2Review는 다음 우선순위로 PR을 구현한 모델 계열을 판별합니다 (PR 본문의 코드 블록 내부는 무시).

1. **PR 본문 헤더**(권장). 처음 인식한 헤더를 사용하므로 아래 문구는 백틱 세 개로 감싸지 말고, 모든 구현 모델을 같은 줄에 적습니다.
   ```markdown
   Implemented-By: Claude + Codex
   ```
   `구현 모델:` 또는 `impl-model:` 표기도 동일하게 인식합니다.
2. **PR 라벨**: `impl:<모델>`, `agent:<모델>`, `model:<모델>` (예: `impl:claude`, `agent:codex`, `model:gemini`).
3. **커밋 트레일러**: PR 커밋 메시지의 `Implemented-By:` 또는 `Co-Authored-By:` 줄.
4. **PR 본문 서명 휴리스틱**.

- **혼합 계열 PR:** 둘 이상의 계열이 감지되면(예: `claude` + `gpt`) 활성화된 리뷰어 중 구현에 참여하지 않은 **제3 계열**(예: `gemini`)에 리뷰를 맡깁니다.
- **구현 계열을 판별할 수 없는 PR:** 기본적으로 건너뜁니다(`review_unknown = false`). 전역 또는 저장소별 `review_unknown = true`로 검토를 요청할 수 있지만 실제 구현 계열은 여전히 모르므로 독립성의 증거로 보지 마세요.

### 5. CLI 실행 모드

아래 예시는 활성 저장소가 하나일 때 쓸 수 있습니다. 여러 개라면 `review` 또는 `verify`에 `--repo owner/repo`를 지정하세요. 드라이런도 `gh`로 PR 정보를 읽지만 검사나 모델을 실행하지 않고 댓글도 남기지 않습니다. 실제 리뷰는 모델 할당량을 쓰고 GitHub에 댓글을 남길 수 있습니다.

```bash
# 1. 단일 PR 드라이런 (리뷰어와 실행 계획만 확인. 댓글은 남기지 않음)
a2review review 42 --dry-run
a2review review 42 --repo owner/repo --dry-run

# 2. 단일 PR 즉시 리뷰 (JSON 출력 지원)
a2review review 42
a2review review 42 --json

# 3. 포그라운드 감시 (폴링 간 설정 재로드, Ctrl+C로 종료)
a2review watch --interval 60
a2review watch --once --dry-run

# 4. 백그라운드 OS 데몬 (macOS launchd / Linux systemd --user)
a2review daemon install --interval 60
a2review daemon status
a2review daemon uninstall

# 5. 현재 head의 리뷰 기록 확인. --require-docs는 문서 전용 예외를 끕니다.
a2review verify 42
a2review verify 42 --repo owner/repo --require-docs

# 6. 리뷰 이력 및 데몬 상태 확인
a2review status
a2review status --json
```

**`verify` 결과 읽기.** 변경 파일 목록을 모두 확인한 결과 루트 `README.md`나 `docs/` 아래의 Markdown 파일(하위 디렉터리 포함)만 바뀌었다면, 기본 종료 코드는 성공입니다. 다만 결과는 `PASS`가 아니라 `SKIP`입니다. 루트의 `README.ko.md`는 예외에 포함되지 않습니다. 자동 리뷰도 이 조건의 문서 전용 PR은 건너뜁니다. `verify --require-docs`는 기존 리뷰 기록을 요구할 뿐 새 리뷰를 만들지는 않습니다. 그 밖의 PR(또는 옵션 지정 시)에는 현재 head 전체 SHA와 일치하는 교차 계열 `PASS`가 필요합니다. worktree 모드에서는 현재 base와 검사 설정까지 일치해야 합니다.

이미 차단된 검토를 해제하려면 로컬 차단 기록과 본인 계정의 확인 요청 댓글보다 **나중에** 작성된 유효한 리뷰 기록이 필요합니다. GitHub에서 댓글 작성자가 소유자, 구성원, 협업자 중 하나로 식별되어야 하고 PR 작성자와 달라야 합니다. 진행 중인 검토는 이 방식으로 해제할 수 없습니다. 안내 댓글 게시 여부가 불확실하면 PR을 직접 확인하세요. 실패한 선행 조건을 고친 뒤 같은 SHA를 다시 평가하려면 `policy_version`을 올리세요. 재검토 상한은 초기화되지 않고 같은 SHA의 안내도 재전송되지 않습니다.

> **포그라운드 감시 참고:** 저장소를 끄거나 제거한 결과는 이미 진행 중인 리뷰가 아니라 다음 폴링부터 반영됩니다. `config.toml`이 삭제되거나 유효하지 않게 되면 오래된 권한을 재사용하지 않고 감시를 중단합니다.

### 6. 설정 파일 (`~/.config/a2review/config.toml`)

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

## 참고 문헌

모델이 자기 출력을 선호하는 현상, 사용자 견해에 동조하는 현상, 여러 에이전트가 일할 때 생기는 조율과 검증 실패를 다룬 연구입니다.

1. Arjun Panickssery, Samuel R. Bowman & Shi Feng. [LLM Evaluators Recognize and Favor Their Own Generations](https://proceedings.neurips.cc/paper_files/paper/2024/hash/7f1f0218e45f5414c79c0679633e47bc-Abstract-Conference.html), NeurIPS 2024.
2. Mrinank Sharma et al. [Towards Understanding Sycophancy in Language Models](https://proceedings.iclr.cc/paper_files/paper/2024/hash/0105f7972202c1d4fb817da9f21a9663-Abstract-Conference.html), ICLR 2024.
3. Mert Cemri et al. [Why Do Multi-Agent LLM Systems Fail?](https://proceedings.neurips.cc/paper_files/paper/2025/hash/b1041e52d3be19f0a9bc491657488e4a-Abstract-Datasets_and_Benchmarks_Track.html), NeurIPS 2025.

## 라이선스

[MIT](LICENSE)
