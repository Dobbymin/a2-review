# 백그라운드 데몬

[English](daemon.md) | [한국어](daemon.ko.md) | [README](../README.ko.md)

먼저 터미널에서 드라이런을 한 번 실행해 설정과 GitHub 접근을 확인하세요. 모델을 호출하거나 댓글을 남기지 않습니다. 데몬을 설치하기 전에는 어떤 저장소와 리뷰어가 켜져 있는지 확인하세요. 설치한 뒤에는 실제 리뷰가 돌아가므로 diff가 모델 제공사로 전송되거나, 할당량을 쓰거나, PR에 댓글이 달릴 수 있습니다.

```bash
a2review watch --once --dry-run
a2review daemon install --interval 60
a2review daemon status
a2review daemon uninstall
```

`sudo`를 쓰지 말고 평소 계정에서 실행하세요. 다른 설정 파일을 쓴다면 설치 명령의 하위 명령 앞에 `--config /absolute/path/to/config.toml`을 적습니다.

| 환경 | 설치되는 파일 | 상태와 로그 |
| --- | --- | --- |
| macOS | 사용자 LaunchAgent `~/Library/LaunchAgents/io.a2review.daemon.plist` | `~/Library/Logs/a2review.log`, `~/Library/Logs/a2review.error.log` |
| Linux | `~/.config/systemd/user/` 아래의 사용자 systemd 타이머와 1회 실행 서비스 | `systemctl --user status a2review.timer`, `journalctl --user -u a2review.service` |

두 환경 모두 주기적으로 `watch --once`를 실행합니다. 터미널에서 쓰던 모델 CLI나 `gh`가 데몬의 PATH에 없거나 그 계정에서 로그인돼 있지 않을 수 있습니다. 재시도하기 전에 로그를 보고, 설정에서 지원한다면 실행 파일 경로를 직접 지정하세요. 대시보드를 닫거나 로그 연결을 끊어도 데몬은 멈추지 않습니다. 더 이상 필요 없으면 제거 명령을 실행하세요.

리뷰어 허용 목록과 일일 상한은 [설정 안내](configuration.ko.md), 알림과 재검토 상한은 [리뷰 정책](review-policy.ko.md)을 참고하세요.
