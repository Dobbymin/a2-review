# Background daemon

[English](daemon.md) | [한국어](daemon.ko.md) | [README](../README.md)

Start with a foreground dry-run to check your configuration and GitHub access. It does not call a reviewer or post comments. Before starting the daemon, check the enabled repositories and reviewer profiles. Once installed, the daemon runs live reviews, which can send diffs to providers, consume quota, and post comments.

```bash
a2review watch --once --dry-run
a2review daemon install --interval 60
a2review daemon status
a2review daemon uninstall
```

Use your normal account, not `sudo`. For a different configuration, put `--config /absolute/path/to/config.toml` before the subcommand when installing.

| Platform | What is installed | Where to look |
| --- | --- | --- |
| macOS | User LaunchAgent at `~/Library/LaunchAgents/io.a2review.daemon.plist` | `~/Library/Logs/a2review.log` and `~/Library/Logs/a2review.error.log` |
| Linux | User systemd timer and oneshot service under `~/.config/systemd/user/` | `systemctl --user status a2review.timer` and `journalctl --user -u a2review.service` |

Both invoke `watch --once` periodically. A provider CLI or `gh` that works in an interactive shell may not be on the daemon's PATH or signed in for that user. Check the log before retrying and set an explicit executable path where available. Stopping the dashboard or detaching from the log stream does not stop the daemon; uninstall it explicitly when done.

See [configuration](configuration.md) for reviewer allowlists and daily caps, and [review policy](review-policy.md) for notice delivery and retry limits.
