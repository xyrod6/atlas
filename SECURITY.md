# Security

Atlas can read your screen and use your mouse and keyboard, so a fault here matters more than in most apps.

## Report a problem

Please don't open a public issue. Use **Report a vulnerability** on the [Security page](https://github.com/xyrod6/atlas/security) of this repository. Say what happens, how to repeat it, and the version. Leave out private data.

## What Atlas guards against

- **Steps you would regret.** A control that sends, deletes, pays, publishes or submits needs your yes, whether it is clicked or reached with the keyboard. So do a command in a terminal, a paste into one, a chat message, a link that carries data and a program from an unusual folder, unless your own spoken words asked for it. A command has to be spoken word for word. A request sends one message without asking, to the person you named or in the chat that was open; the wording may be the model's. The check is in the code, after the model, so no model can skip it.
- **Text on the screen that gives orders.** Everything read from the screen is passed on as data, and marked as such. This helps, but no model is immune. That is why the check above does not depend on the model, and why only what you said counts as your request, never text on the screen.
- **Other programs using Atlas.** It takes requests only from your microphone: while you hold the shortcut, or while listening is switched on, by a press or all the time. It opens no port and no socket. A spoken yes counts only while you hold the shortcut, and only if you began it after the question was there; otherwise a yes needs a key or a click, so a video cannot approve anything. If Atlas listens all the time, it does not listen while the Mac sleeps or is locked, and you can have it react only to sentences that begin with its name. A voice from a video or from somebody in the room can still make a request then, so steps you would regret need your yes there too.
- **Atlas using itself or macOS.** Its own windows are out of its reach, so it cannot press its own *Allow*. It never answers the permission and password dialogs of macOS either.
- **Downloads that were tampered with.** The models and their tools are pinned to fixed versions, and every download is checked against a known fingerprint before it is used. A file that another program changes on your Mac afterwards is not noticed.

## What it cannot guard against

- A program that already runs under your user account can do most of what Atlas can.
- Risky controls are recognised by their names, in English and 17 other European languages. A button that hides what it does, or one in another language, can fool any list of words.
- Some routes look the same as ordinary use: a terminal inside a web page, an address typed into the browser's address bar, the single-key shortcuts of web apps, a program whose ending Finder hides, or one opened from the browser's download list. If you ask Atlas to paste into a terminal, it does not check what the clipboard holds.
- The service behind your planner sees what Atlas sends it.

Only the newest version gets fixes.
