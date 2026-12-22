# A2Review

[English](README.md) | [한국어](README.ko.md) | [![CI](https://github.com/Dobbymin/a2-review/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Dobbymin/a2-review/actions/workflows/ci.yml) [![라이선스: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE) [![Rust 안정 버전](https://img.shields.io/badge/Rust-stable-orange.svg)](https://www.rust-lang.org/tools/install)

A2Review는 GitHub PR을 구현에 참여하지 않은 모델 계열에 보내 검토를 맡기고, 어느 커밋을 봤는지 기록합니다. 결과는 PR 댓글로 남기며 승인이나 병합은 하지 않습니다.

![예시 저장소를 띄운 A2Review 터미널 대시보드](assets/tui-demo.gif)

## 빠른 시작

macOS 또는 Linux와 [GitHub CLI](https://cli.github.com/) 2.81 이상이 필요합니다. 구현 모델과 다른 계열의 리뷰어 CLI를 하나 준비하고 로그인하세요(`claude`, `codex`, `gemini` 또는 사용자 정의 CLI). `agy`는 기본으로 꺼져 있습니다. `agy` 리뷰는 항상 모든 도구를 막는 거부 규칙과 함께 실행되며, 설치된 `agy`가 그 규칙을 지키는지 `a2review doctor --smoke`로 확인한 뒤에만 사용합니다. 확인 전에는 건너뜁니다(`isolation_unverified`). 사용하려면 `~/.config/a2review/config.toml`에서 `agy-gemini`를 `enabled = true`로 바꾸고 `a2review doctor --smoke`를 실행하세요. `agy`를 업데이트하면 다시 확인해야 합니다.

```bash
cargo install --locked --git https://github.com/Dobbymin/a2-review.git a2review-cli
a2review
a2review review 42 --repo owner/repo --dry-run
a2review review 42 --repo owner/repo
```

위 명령은 소스에서 빌드하므로 안정 버전 Rust가 필요합니다. [안정 릴리스](https://github.com/Dobbymin/a2-review/releases)가 게시되면 Apple Silicon Mac과 Ubuntu 22.04 이상(x86_64 또는 ARM64)에서 Rust 없이 설치할 수 있습니다.

```bash
mkdir a2review-download
cd a2review-download
gh release download --repo Dobbymin/a2-review --pattern install.sh
bash install.sh
```

Cargo로 설치했다면 위 명령을 한 번만 실행하세요. Cargo의 기존 실행 파일을 교체하므로 먼저 A2Review를 닫아야 합니다. 데몬이 아직 활성 상태라면 운영을 멈출 수 있는 시간에 전환하세요. 진행 중인 리뷰를 강제 종료하지 말고, 데몬이 꺼진 상태에서 시작하고, 설치가 끝날 때까지 A2Review나 데몬을 다시 켜지 마세요. 기존 바이너리가 Cargo 기본 경로에 없다면 `CARGO_INSTALL_ROOT`에 기존 `bin`의 상위 디렉터리를 지정하세요. 설치 스크립트는 데몬 정의, 설정, 리뷰 기록을 바꾸지 않습니다. 실행이 멈췄는지 확인할 수 없으면 기존 바이너리도 건드리지 않습니다. 설치 후 데몬은 계속 쓰려는 경우에만 다시 켜세요.

이후에는 대시보드 `,` 화면의 **업데이트** 또는 `a2review update`로 업데이트하세요. 공식 GitHub 릴리스의 해시를 검증하고 진행 중인 리뷰가 끝날 때까지 기다린 뒤 교체합니다. 새 바이너리의 실행 또는 기존 설정 호환성 검사가 실패하면 이전 버전을 복구합니다. 실행 중인 watch와 TUI는 안전한 시점에 새 버전을 다시 열고, 주기 실행 데몬은 기존 설정을 유지한 채 다음 예약 실행부터 새 버전을 사용합니다.

처음 실행하면 안내에 따라 GitHub에 로그인하고 저장소를 고르세요. `owner/repo`와 `42`를 실제 저장소와 PR 번호로 바꾸고, [구현 모델을 표시한](docs/review-policy.ko.md) 뒤 선택된 리뷰어가 설치돼 있고 로그인 상태인지 확인하세요. 드라이런은 GitHub 정보만 읽습니다. 실제 리뷰는 diff를 모델 제공사에 보낼 수 있고, 할당량을 쓰며 GitHub에 댓글을 남길 수 있습니다.

## 리뷰할 때 달라지는 점

| 필요한 것 | A2Review의 동작 |
| --- | --- |
| 다른 관점 | PR을 연 CLI 이름과 무관하게 감지된 모든 구현 모델 계열을 리뷰 후보에서 뺍니다. |
| 어느 코드를 봤는지 확인 | PR head의 전체 SHA를 검토 기록과 대조합니다. `worktree-readonly`를 켜면 base도 고정하고 PR 코드를 실행하지 않은 채 diff의 공백 오류를 검사할 수 있습니다. |
| 멈춰야 할 때 중단 | 판정을 정해진 형식으로 기록합니다. 설정한 검사가 실패하면 모델을 호출하지 않습니다. 검토가 중단됐거나 재검토 상한을 넘으면 사람이 확인해야 할 수 있습니다. |

## 리뷰가 진행되는 순서

1. **감지:** PR에서 구현 모델 계열을 찾고 조건에 맞는 리뷰어를 고릅니다.
2. **비교:** 기본 모드에서는 `gh`로 diff를 읽습니다. worktree 모드에서는 기준을 고정한 로컬 Git diff를 읽고, 공백 검사를 켰다면 모델 호출 전에 실행합니다.
3. **검토:** 어댑터에서 정해진 형식의 판정을 받습니다. 댓글을 올리기 전에 PR head를 다시 확인합니다.
4. **확인:** 병합 전 `a2review verify 42 --repo owner/repo`로 현재 검토 기록을 확인합니다. 이 기록은 GitHub 승인이 아닙니다. 문서만 바뀐 일부 PR은 `PASS` 대신 `SKIP`을 반환합니다. [리뷰 정책](docs/review-policy.ko.md)에서 조건을 확인할 수 있습니다.

## 자주 쓰는 명령

| 할 일 | 명령 |
| --- | --- |
| 대시보드 열기 | `a2review` |
| 대시보드 없이 상태 요약과 명령 보기 | `a2review --plain` |
| 저장소 연결하기 | `a2review repo add owner/repo` |
| 최신 안정 버전으로 업데이트하기 | `a2review update` |
| 터미널을 열어둔 채 PR 감시하기 | `a2review watch` |
| 백그라운드에서 주기적으로 확인하기 | `a2review daemon install --interval 60` |
| 현재 커밋의 검토 기록 확인하기 | `a2review verify 42 --repo owner/repo` |
| 최근 리뷰와 데몬 상태 보기 | `a2review status --json` |

<details>
<summary>리뷰어 어댑터</summary>

| CLI | 모델 계열 |
| --- | --- |
| `claude` | Claude |
| `codex` | GPT |
| `gemini` | Gemini |
| `agy` | 실제 모델 계열을 지정합니다. 초기 설정은 Gemini를 사용합니다. |
| 사용자 정의 실행 파일 | 실제 계열과 인자 템플릿을 지정합니다. |

사용할 수 있는 모델 ID는 CLI와 계정에 따라 다릅니다. 리뷰어를 제한하거나 모델을 바꾸려면 [설정 안내](docs/configuration.ko.md)를 보세요.

</details>

**주의:** 두 리뷰 모드 모두 OS 샌드박스가 아닙니다. 신뢰할 수 있는 어댑터에 필요한 권한만 주세요. 큰 diff는 잘릴 수 있으며 모델 판정이 CI나 사람의 판단을 대신하지는 않습니다.

## 자세한 안내

- [사용법과 대시보드 단축키](docs/usage.ko.md)
- [리뷰 정책, 개인정보, 참고 연구](docs/review-policy.ko.md)
- [설정과 어댑터 예제](docs/configuration.ko.md)
- [백그라운드 데몬 설치와 로그](docs/daemon.ko.md)
- [Graphify로 로컬 코드 탐색하기](docs/graphify.ko.md)

[MIT](LICENSE)
