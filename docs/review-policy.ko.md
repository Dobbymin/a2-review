# 리뷰 정책과 참고 연구

[English](review-policy.md) | [한국어](review-policy.ko.md) | [README](../README.ko.md)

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
| 실행 방식 | PR 하나를 리뷰하거나 터미널에서 감시할 수 있습니다. 필요하면 OS 데몬으로 백그라운드에서 실행할 수도 있습니다. 내장 어댑터는 `claude`, `codex`, `gemini`, `agy`이며 사용자 정의 어댑터도 지원합니다. 인증 오류나 쿼터 오류가 나도 다른 제공사로 자동 전환하지 않습니다. |

### 구현 범위와 남은 과제

현재 제공하는 결정적 검사는 `diff-whitespace` 하나입니다. 테스트, 린트, 스키마 검사는 임의로 실행할 수 없으니 CI에서 계속 돌리세요. 계열명과 리뷰 헤더는 사용자가 적은 정보이지 신원 인증이 아닙니다. 메타데이터 일부를 가려도 익명이 보장되지 않고, 형식이 맞는 지적도 틀릴 수 있습니다. 영향이 큰 변경에는 별도 테스트와 사람의 판단이 필요합니다.

### 개인정보와 신뢰 범위

- 기본 `diff-only`는 PR 파일을 체크아웃하지 않고 `gh`로 diff를 읽습니다. 큰 diff는 `max_diff_chars`에서 잘릴 수 있습니다. `PASS`여도 잘린 부분까지 검토한 것은 아닙니다. 포크 PR은 명시적으로 허용하지 않는 한 차단합니다.
- 실제 리뷰를 실행하면 설정한 어댑터로 PR 내용을 보냅니다. 어댑터는 이 내용을 모델 제공사에 전송할 수 있습니다. 두 컨텍스트 모드 모두 빈 디렉터리에서 리뷰어를 시작하고 자식 프로세스 환경에서 `GH_TOKEN`과 `GITHUB_TOKEN`을 제거합니다. **두 모드 모두 OS 샌드박스가 아닙니다.** 프로세스가 다른 자격 증명과 파일에 접근할 수 있으므로 신뢰하는 어댑터와 최소 권한 계정을 쓰세요.
- 결과는 PR 댓글이지 GitHub 필수 상태 검사가 아닙니다. 작성자 신뢰와 병합 조건은 저장소 정책으로 강제하세요. 일반적인 diff-only `verify`는 헤더, 계열, 현재 head를 확인할 뿐 댓글 작성자까지 인증하지 않습니다. 문서 전용 예외와 차단 해제 조건은 아래 검증 설명을 참고하세요.

## PR에 구현 모델 표시하기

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

## 병합 전 검토 기록 확인

**`verify` 결과 읽기.** 변경 파일 목록을 모두 확인한 결과 루트 `README.md`나 `docs/` 아래의 Markdown 파일(하위 디렉터리 포함)만 바뀌었다면, 기본 종료 코드는 성공입니다. 다만 결과는 `PASS`가 아니라 `SKIP`입니다. 루트의 `README.ko.md`는 예외에 포함되지 않습니다. 자동 리뷰도 이 조건의 문서 전용 PR은 건너뜁니다. `verify --require-docs`는 기존 리뷰 기록을 요구할 뿐 새 리뷰를 만들지는 않습니다. 그 밖의 PR(또는 옵션 지정 시)에는 현재 head 전체 SHA와 일치하는 교차 계열 `PASS`가 필요합니다. worktree 모드에서는 현재 base와 검사 설정까지 일치해야 합니다.

이미 차단된 검토를 해제하려면 로컬 차단 기록과 본인 계정의 확인 요청 댓글보다 **나중에** 작성된 유효한 리뷰 기록이 필요합니다. GitHub에서 댓글 작성자가 소유자, 구성원, 협업자 중 하나로 식별되어야 하고 PR 작성자와 달라야 합니다. 진행 중인 검토는 이 방식으로 해제할 수 없습니다. 안내 댓글 게시 여부가 불확실하면 PR을 직접 확인하세요. 실패한 선행 조건을 고친 뒤 같은 SHA를 다시 평가하려면 `policy_version`을 올리세요. 재검토 상한은 초기화되지 않고 같은 SHA의 안내도 재전송되지 않습니다.

## 참고 문헌

모델이 자기 출력을 선호하는 현상, 사용자 견해에 동조하는 현상, 여러 에이전트가 일할 때 생기는 조율과 검증 실패를 다룬 연구입니다.

1. Arjun Panickssery, Samuel R. Bowman & Shi Feng. [LLM Evaluators Recognize and Favor Their Own Generations](https://proceedings.neurips.cc/paper_files/paper/2024/hash/7f1f0218e45f5414c79c0679633e47bc-Abstract-Conference.html), NeurIPS 2024.
2. Mrinank Sharma et al. [Towards Understanding Sycophancy in Language Models](https://proceedings.iclr.cc/paper_files/paper/2024/hash/0105f7972202c1d4fb817da9f21a9663-Abstract-Conference.html), ICLR 2024.
3. Mert Cemri et al. [Why Do Multi-Agent LLM Systems Fail?](https://proceedings.neurips.cc/paper_files/paper/2025/hash/b1041e52d3be19f0a9bc491657488e4a-Abstract-Datasets_and_Benchmarks_Track.html), NeurIPS 2025.
