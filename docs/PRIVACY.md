# What goes where

Atlas has no server, no account and no telemetry. This is everything that leaves your Mac, and everything that is kept.

## What leaves your Mac

| | What | When | To whom |
|---|---|---|---|
| Planner | Your request, the list of controls in the app in front (their names and values, so also text that is on the screen), a picture of the screen, and what was done so far in this session | During a task, from the moment you start speaking | The service you chose, and nobody else. With a local model or no planner: nowhere |
| Model downloads | An ordinary download | When you press Download | `huggingface.co` (the models), `github.com` and `releases.astral.sh` (the Python tools), `pypi.org` and `files.pythonhosted.org` (Python packages) |

The small model runs on your Mac, and so does speech recognition: the sound is never sent or stored.

With a planner in the cloud, do not count on a step staying on your Mac just because the small model did it. To save time Atlas asks both at once, the planner may check the result at the end, and it is told what was done before. If nothing may leave your Mac, use a local planner or none.

**If Atlas listens all the time:** every sentence it hears, also one that was meant for somebody else in the room, goes to the planner with the controls and a picture of the screen, because the planner is what decides whether it was a request. Hold-to-talk sends only what you say while you hold the keys. With *Only when I say "Atlas" first* switched on, only sentences that begin with the name are sent.

**So:** what is on your screen while Atlas works can reach the service you picked. Close what it should not see, or block the app in the settings.

## What is kept on your Mac

- **Settings and app rules**, in `~/Library/Application Support/io.github.xyrod6.atlas`.
- **A log** in `logs` inside that folder, with times, counts and error codes. It holds no requests, no typed text and no screen text. It does say when and why Atlas was switched on or off and the microphone opened or closed, and how many words of an utterance were dropped, never the words. If an install fails, an `install.log` next to the model says why; it can name folders on your Mac.
- **With a ChatGPT plan as planner:** the picture of the screen lies in `~/.cache/atlas-planner` for the moment that Codex reads it, and is deleted afterwards. What a crash leaves behind is deleted at the next start.
- **The small model** with its own Python environment, and **the speech model**, in the same folder. The settings remove them again.
- **A counter** of planner calls per day (`atlas-usage.json`), so that a limit you set holds after a restart. Numbers only.
- **The small model's log** (`logs/hand.log`): times and error messages of that program, no requests and no screen text.
- **An API key**, if you use one, in the macOS Keychain.

Earlier requests of a session are remembered so that "do that again" works. They are in memory only and gone when you quit.

## For developers

Detailed traces with screen text exist for finding faults. They are written only by a development build, and only when you set `ATLAS_TRACE` to a folder. `ATLAS_RAW` does the same for the planner's raw answers in the log, also only in a development build.

## Your plan's usage

With a Claude subscription, Atlas keeps one `claude` process warm and asks it once per planner turn. If an answer takes longer than 4.5 seconds, it asks a second process the same question and takes the first answer, which uses a little more of your plan. `"hedge_after_ms": 0` in `atlas-settings.json` switches that off, and `"planner_daily_cap": N` limits the calls per day.
