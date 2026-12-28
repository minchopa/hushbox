# Changelog

## 0.6.0

- New inbox window: a light list of the unread mails of every account. It is what Hushbox opens now. Closing it minimizes it, so it stays in the dock or taskbar and comes back at once. A click on a mail opens it in Gmail.
- Closing Gmail frees its memory after 10 seconds instead of 3 minutes. If the old value of 180 seconds is in your settings, it becomes 10; choose another one in the settings window.
- A minimized Gmail or settings window now stays open. Before, it could disappear from the taskbar after the wait.
- New-mail notifications show the sender, the subject and the start of the text. In the settings window, choose 「제목 + 내용 미리보기」 (default), 「제목만 표시」 or 「내용 숨김」. A click opens the inbox window.
- The settings window has a button, 「알림 미리보기(테스트)」, that shows a sample notification.
- `hushbox-daemon --gmail` opens Gmail directly.

Earlier versions are described on the [releases page](https://github.com/minchopa/hushbox/releases).
