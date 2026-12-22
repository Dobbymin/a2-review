# 사용법과 대시보드

[English](usage.md) | [한국어](usage.ko.md) | [README](../README.ko.md)

## 1. 사전 준비 및 빌드

- [GitHub CLI (`gh`)](https://cli.github.com/) **2.81 이상**
- 최신 안정 Rust 툴체인(Edition 2024). 실리뷰는 macOS 또는 Linux에서 실행합니다.
- 실리뷰에는 태그에 적힌 구현 모델과 **다른 계열**을 실제로 호출할 수 있는 신뢰된 CLI가 필요합니다(`claude`, `codex`, `gemini`, `agy` 또는 사용자 정의 CLI). 리뷰를 실행하는 컴퓨터에 구현자의 CLI까지 설치할 필요는 없습니다.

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

## 2. 첫 실행 및 대화형 TUI 대시보드

터미널에서 `a2review`를 실행하면 전체 화면 대시보드가 열립니다.

- 첫 실행 시 `gh` 브라우저 로그인을 안내하고, 활성 `github.com` 계정의 저장소를 검색하고 여러 개를 골라 연결할 수 있습니다. 키워드로 찾고 방향키로 이동하세요. `Space`로 선택하고 `Enter`로 저장합니다. `owner/repo`를 직접 입력해도 됩니다.
- 선택을 완료하면 `~/.config/a2review/config.toml`이 생성되며, 저장소 선택을 취소하면 이 설정 파일은 생성되지 않습니다.
- 새로 연결된 저장소는 기본적으로 **`diff-only`** 컨텍스트를 사용합니다. 저장소를 연결해도 리뷰어가 즉시 시작되지는 않지만, **이미 실행 중인 데몬**은 다음 폴링에서 해당 저장소의 PR을 검토할 수 있습니다. 비공개 저장소를 켜기 전에 어떤 리뷰어 CLI가 활성화돼 있는지 확인하고 PR에서 `Enter`, `p`를 차례로 눌러 미리 점검하세요.

### PR 현황판

첫 화면에는 활성 저장소의 열린 PR이 상태별로 모입니다. 선택한 PR의 이유와 최근 기록은 오른쪽에 나옵니다.

| 묶음 | 들어가는 PR |
| --- | --- |
| **! 조치 필요** | 변경 요청, 리뷰 실패, 검사 실패, 사람 확인 필요, 구현 모델 미표시 등 |
| **~ 진행 중** | 지금 리뷰하는 PR |
| **· 대기** | 현재 커밋을 아직 리뷰하지 않은 PR |
| **✓ 완료** | 현재 커밋이 교차 리뷰를 통과한 PR |
| **- 제외** | 초안, 문서만 바뀐 PR, 설정에서 막은 포크 PR |

| 키 / 입력 | 동작 |
| --- | --- |
| `↑` / `↓` | PR 이동. 상세와 기록에서는 한 줄 스크롤 |
| `PgUp` / `PgDn`, `Home` / `End` | 한 페이지 이동, 처음 / 끝으로 이동 |
| `Enter` | 선택한 PR에 맞는 동작: 대기 중이면 리뷰, 실패·중단이면 다시 리뷰, 나머지는 GitHub에서 열기 |
| `→` | 선택한 PR 상세 |
| `a` | 자동 리뷰(데몬) 켜기·끄기 |
| `←` / `Esc` | 목록으로 돌아가기 |
| `o` | 선택한 PR을 GitHub에서 열기 |
| `r` | PR 목록 새로고침 |
| `l` | 전체 기록. `e`로 전체, 오류만, 실행 출력을 전환 |
| `,` | **설정**: 저장소 추가·켜기·끄기, GitHub 계정, 업데이트, 리뷰어 상태 |
| `x` / `Ctrl+C` | 대시보드에서 시작한 리뷰 중단 |
| `?` | 전체 단축키 보기 (아무 키나 누르면 닫힘) |
| `m` | 터미널 텍스트 복사를 위해 마우스 캡처 해제 |
| `q` | 종료 및 터미널 복구 |

`j` / `k`, `g` / `G`, `Ctrl-d` / `Ctrl-u`도 쓸 수 있습니다.

- 리뷰를 시작하기 전에 PR과 리뷰어를 보여 주고 확인을 받습니다. `Enter`는 실행, `p`는 모델 호출과 댓글 없는 미리보기, `Esc`는 취소입니다. 자동 리뷰 전환, 리뷰 중단, 리뷰 중 종료도 확인을 받습니다.
- 리뷰는 한 번에 하나만 실행됩니다. 다른 리뷰가 진행 중이면 그 사실을 알리고 예약하지 않습니다.
- PR 목록은 대시보드를 열 때, 여기서 시작한 작업이 끝났을 때, 그리고 60초마다 GitHub에서 다시 읽습니다. 저장소당 최대 30개입니다. 조회에 실패한 저장소는 이전 목록을 유지하고 목록 아래에 알립니다.
- 80칸 이상이면 목록과 상세를 나란히 보여 주고, 그보다 좁으면 하나씩 보여 줍니다.
- 실행 중인 작업의 출력은 화면 아래쪽에 나오며, 최근 1,000줄을 `l`에서 볼 수 있습니다.
- 설정의 **리뷰어**에는 켜 둔 CLI를 실행할 수 있는지가 나옵니다. 모델 로그인까지 확인하려면 `a2review doctor --smoke`를 실행하세요. `Enter`로 리뷰어를 켜고 끄며, 추가하거나 모델을 바꿀 때는 `config.toml`을 고칩니다.
- `a2review --plain`은 상태 요약과 명령만 출력하고 끝납니다. 스트림을 리다이렉트했거나 CI, `TERM=dumb` 환경에서도 같습니다. 이전 버전의 번호 선택 메뉴는 없어졌으며, 같은 일은 출력된 명령으로 할 수 있습니다.
- `NO_COLOR=1`은 대시보드를 유지하되 색상과 강조를 끕니다.
- `a2review --json`은 `a2review status --json`의 단축 실행입니다.
- **중단 동작 (macOS/Linux):** `x`, `Ctrl+C`, 종료로 리뷰를 중단하면 모델 프로세스도 함께 끝납니다. 해당 PR은 중단됨으로 표시되고 다시 리뷰할 수 있습니다. **대시보드를 닫아도 자동 리뷰는 꺼지지 않습니다.** 끄려면 `a`를 누르거나 `a2review daemon uninstall`을 실행하세요.

## 3. 인증 및 저장소 관리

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

## 4. CLI 실행 모드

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

> **포그라운드 감시 참고:** 저장소를 끄거나 제거한 결과는 이미 진행 중인 리뷰가 아니라 다음 폴링부터 반영됩니다. `config.toml`이 삭제되거나 유효하지 않게 되면 오래된 권한을 재사용하지 않고 감시를 중단합니다.

데몬의 설치 조건과 로그는 [데몬 안내](daemon.ko.md)를 참고하세요.
