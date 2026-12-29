# Changelog

## 0.7.0

- New look for the inbox window: a card for each mail with the sender's initial, a dot for unread mail, clear type sizes and a dark and a light theme that follow the system. In a wide window the mails keep to a column in the middle.
- A mail that comes in while the window is open is marked 「새 메일」 until you leave the window.
- The settings window has the same colours and buttons.
- Fixed on Windows: a mail without any text could end the inbox window.

## 0.6.1

- Fixed on Windows: Hushbox now uses the proxy set in Windows, also one from a setup script. Without it, the update check and the mail list failed on company networks although Gmail itself opened.
- The update check has a second way when GitHub refuses the first one, which happens when many people share one address.
- Fixed on Windows: a security program such as V3 that holds a new file for a while no longer makes the update fail. Hushbox waits and tries again.
- When a check or an update fails, the settings window and the notification say why in Korean, and a button opens the page for installing by hand.
- An empty inbox window now says why it is empty and what to do. On Linux it also has a 「Gmail 열기」 button in the middle.

If the update fails in 0.6.0 or older, install this version by hand once. Your sign-in and settings stay.

## 0.6.0

- New inbox window: a light list of the unread mails of every account. It is what Hushbox opens now. Closing it minimizes it, so it stays in the dock or taskbar and comes back at once. A click on a mail opens it in Gmail.
- Closing Gmail frees its memory after 10 seconds instead of 3 minutes. If the old value of 180 seconds is in your settings, it becomes 10; choose another one in the settings window.
- A minimized Gmail or settings window now stays open. Before, it could disappear from the taskbar after the wait.
- New-mail notifications show the sender, the subject and the start of the text. In the settings window, choose 「제목 + 내용 미리보기」 (default), 「제목만 표시」 or 「내용 숨김」. A click opens the inbox window.
- The settings window has a button, 「알림 미리보기(테스트)」, that shows a sample notification.
- `hushbox-daemon --gmail` opens Gmail directly.

Earlier versions are described on the [releases page](https://github.com/minchopa/hushbox/releases).
