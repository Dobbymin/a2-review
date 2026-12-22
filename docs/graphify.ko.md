# Graphify로 코드 탐색하기

[English](graphify.md) | [한국어](graphify.ko.md) | [README](../README.ko.md)

Graphify는 함수와 모듈의 관계를 그래프로 만들어 코드 탐색을 돕습니다. 개발할 때만 쓰는 선택 도구이며 A2Review 실행에는 필요하지 않습니다.

## 생성과 갱신

Graphify CLI를 설치한 뒤 저장소 루트에서 실행하세요(검증 버전 0.9.129).

```sh
(
  set -e
  umask 077
  test ! -L graphify-out
  mkdir -p graphify-out
  chmod 700 graphify-out
  graphify extract . --code-only --cargo --max-workers 2
  graphify cluster-only . --no-label --no-viz
)
```

위 로컬 AST 분석 명령만 사용합니다. 자동 Git 훅을 설치하거나 의미 추출, AI 커뮤니티 이름 생성을 켜지 마세요. 소스를 바꾸거나 브랜치를 전환하면 그래프를 갱신하세요. macOS에서는 `sandbox-exec`로 네트워크를 차단한 상태에서도 실행할 수 있습니다.

## 조회

```sh
graphify query "review_single_pr"
graphify explain "verify_pr"
```

`graphify-out/GRAPH_REPORT.md`와 `graphify-out/graph.json`에서 관련 코드의 위치를 찾고, 현재 소스와 테스트를 확인하세요. 그래프에 관계가 빠져 있거나 이전 코드가 남아 있을 수 있습니다.

## 분석 범위

이 저장소 안에서만 분석합니다. 다른 경로에 저장된 실행 설정, 리뷰 기록, PR diff와 자격 증명은 분석하지 않습니다. `.graphifyignore`와 `.gitignore`는 로컬 설정, 에이전트 작업 기록, 별도 워크트리, 빌드 산출물, 데이터 파일 등을 제외합니다. 민감한 경로를 추가했다면 분석 전에 제외 규칙을 확인하고 가능하면 깨끗한 체크아웃에서 실행하세요. 그래프에는 코드에서 추출한 정보가 담기므로 로컬에만 보관하고 Git이나 외부 서비스에 전송하지 마세요.
