# Changelog

## 0.10.1 (2027-01-01)

- Fixed on Linux: Gmail said that this browser version is no longer supported. Hushbox gave a fixed Safari version from 2023; now WebKit gives its own.
- Fixed: after a sign-out, Hushbox started with an empty window and opened Google's page about Gmail in the browser. It now shows Google's sign-in, also when a mail link starts it.

## 0.10.0 (2026-12-30)

- A notification of one new mail now opens that mail. With several, it opens the inbox window as before.
- Notifications can be turned off for a sender or a whole domain: right-click a mail in the inbox window. The mail stays in the list. The settings window lists the senders (`mute` in `config.toml`, plain text).
- Accounts can have short names (a `[labels]` table in `config.toml`), shown in the list and in notification titles. A hand edit applies after a restart or the next setting change.
- Inbox search understands `from:` and `account:`.
- The inbox and Gmail windows reopen at their last size (on Windows also at their last place), and the split between the list and the mail can be dragged and is remembered.
- Linux: `Ctrl+Q` in the Gmail window now closes the window instead of quitting Hushbox.
- Fewer wakeups while idle: the daemon sleeps until its next deadline instead of looking five times a second, and on Windows the tray no longer polls.
- A mail of the same second as the oldest of a full feed is no longer announced again.
- Windows: clicking the body of a notification now does what its button does. Before, only the button worked.
- Windows: a left click on the tray icon opens the inbox window; the menu is on the right button. The tooltip tells how many unread mails there are.
- An update no longer closes Gmail or a draft you are using. It is downloaded and checked, and installed after you close the window.
- Inbox window keys: `J`/`K`, `O`, `R`, `/`, `0`-`9` for the accounts, and `Esc` to clear the search or minimize. `Ctrl+Q` there now minimizes the window instead of quitting Hushbox.
- Typing AltGr characters in the inbox window no longer triggers shortcuts.
- Windows: Gmail can be zoomed with `Ctrl` and `+`, `-`, `0` or the mouse wheel.
- Windows: the uninstaller asks whether to delete your sign-in and settings, and removes the notification registration. Setup and uninstall first ask Hushbox to quit (`hushbox-daemon --quit`, new) before ending it by force.
- Windows: the inbox window keeps the keyboard where it was when you come back, a right click in the preview gives it the keyboard, unrelated system setting changes no longer reload its colours, and old Windows 10 builds no longer call the unnamed dark-menu functions.
- A new mail that arrives after a newer one is now announced. With fewer than 20 unread mails, marking an older mail unread can announce it once.
- A feed answer over 1 MiB is refused.

## 0.9.0

- A calmer look for the inbox window and the settings window, with the greys, sizes and spaces of Astryx, Meta's open design system. The list and the mail share one sheet on the ground of the window.
- Less decoration: the coloured circles, blue number badges, dots and the lines between mails are gone. The sender, subject and text differ by size and weight. Blue is left for new mail, marked text and the keyboard.
- The mail on the right has more room: the buttons on top, a large subject, then who sent it and when, then the text with wider lines.
- Windows: text, icons and round corners are drawn with Direct2D and DirectWrite, so their edges are smooth.
- Windows: a thin scroll bar takes the place of the old white one. It shows while you scroll or point at the list, and you can drag it.
- Windows: the account menu of a small window follows the dark theme.
- The license names minchopa as the copyright holder, also in the Windows installer.

## 0.8.0

- The inbox window is now a mail app with three panes: accounts on the left, the list in the middle, and the selected mail on the right. A smaller window shows two panes or only the list.
- Click an account to see only its mail. Each one shows how many unread mails it has.
- Search as you type: sender, address, subject, text and account. It looks through the recent unread mails that Gmail's feed brings.
- The right pane shows the subject, the sender with address, the time and the start of the text. 「Gmail에서 열기」 opens the mail. 「답장」 opens a new draft to the sender in the right account. It is not part of the conversation, because the feed does not say what Gmail needs for that.
- In the three-pane window a click selects a mail; a double click or Enter opens it. In a smaller window a click opens it, as before.
- New colours for the dark and the light theme, also in the settings window. On Windows 10 and 11 the title bar follows the theme.
- Fixed: a click between two mails could open one of them, and a mail lost its 「새 메일」 mark when its text changed.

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
