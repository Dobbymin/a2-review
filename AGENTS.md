# A2Review 개발 안내

## 코드 구조 탐색

- `graphify-out/GRAPH_REPORT.md`와 `graphify-out/graph.json`이 있으면 관련 파일과 함수 관계를 찾는 데 활용한다. 현재 소스와 테스트를 직접 확인한 뒤 판단한다. 그래프가 없으면 평소 방식대로 코드를 탐색한다.
- 그래프를 생성하거나 갱신할 때는 [Graphify 사용법](docs/graphify.ko.md)의 로컬 코드 분석 명령만 사용한다. 외부 AI API와 자동 Git 훅을 사용하지 않는다. 실제 리뷰 기록이나 실행 설정 파일은 분석하지 않는다.
