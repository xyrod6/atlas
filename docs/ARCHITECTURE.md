# Architecture

This page explains how Atlas works, why most of its steps are fast, and how one step travels through the code.
Paths are relative to `src-tauri/src/atlas/` unless they say otherwise.

## 1. The idea

1. A large model is good at understanding a request, but asking it before every click is slow.
2. Most single steps are easy once the screen is a short list of named controls, so a small model on your Mac can
   choose them.
3. Atlas therefore has two minds: a large **planner** that thinks, and the small model
   [Sleight-2B](https://huggingface.co/xyrod6/Sleight-2B) that does the steps it is sure of.
4. Neither of them touches the Mac: each only names a step, and the same code checks and performs it.
5. After each step Atlas reads the screen again, and the next step is chosen from what is really there.

## 2. The parts

```mermaid
flowchart TB
    mic[Microphone] --> voice[Speech to text, on the Mac]
    voice --> rt[Runtime: what happens next]
    desk[App in front] -->|accessibility tree| snap[Snapshot: numbered controls]
    snap --> rt
    rt -->|simple command| gate
    rt -->|request and snapshot| port[Planner port]
    port --> small[Sleight-2B]
    small -->|sure: one step| gate[Gate: fresh, allowed, risky?]
    small -->|not sure| planner[Planner]
    planner -->|lines of commands| gate
    gate -->|risky| ask[Ask the person]
    ask -->|yes| gate
    gate -->|safe| act[Actuator: do and check]
    act --> desk
    act -->|receipt| rt
    rt --> overlay[Overlay: cursor, bubble, marks]
    hands[Your mouse and keyboard] -->|pause, stop| rt
```

Two pieces hold this together.

- The **runtime** (`runtime.rs`) decides what happens next. `Runtime::step` takes one `Input` and the time, and
  returns a list of `Effect`s. It has no thread, no clock and no access to the Mac, so its rules can be tested
  without a desktop.
- The **executor** (`executor.rs`) carries the effects out, in order. Everything that touches the Mac sits behind a
  trait: `DeskPort` for reading and acting, `PlannerPort` for both models. The real versions are in `mac/` and
  `plan/port.rs`.

The planner port runs on its own thread, so a slow model never blocks the executor.

This is a request whose first step the small model does, and whose second needs the planner:

```mermaid
sequenceDiagram
    actor You
    participant V as Voice
    participant R as Runtime
    participant S as Sleight-2B
    participant P as Planner
    participant G as Gate
    participant A as Actuator
    You->>V: hold the shortcut and speak
    V->>R: speech has started
    R->>A: read the screen ahead of time
    V->>R: final words
    R->>S: request and controls
    S-->>R: letter "C", 99 % sure
    R->>G: press control C
    G->>A: safe, still the same control
    A-->>R: receipt: delivered, change seen
    R->>S: request, steps done, new controls
    S-->>R: letter "F", 61 % sure
    R->>P: request, controls, picture, steps done
    P-->>R: click @4
    R->>G: press control 4
    G->>A: safe, still the same control
    A-->>R: receipt: delivered, change seen
    R->>S: everything done?
```

The percentages are examples. Very simple commands need no model at all. `resolver.rs` is a small fixed grammar for things like opening an app by
name.

## 3. How Atlas sees

macOS apps describe their windows to screen readers through the **accessibility tree**: every button, field, row and
menu with its role, name, value and place. Atlas reads the same tree. `walk.rs` walks it, what is in view first, and
makes a `Snapshot` (`model.rs`). The walk has a budget (`WalkBudget`): at most 1,500 elements and 2 seconds. If it
runs out, the snapshot says that it is cut, and later rules are more careful with it.

`serialize.rs` turns a snapshot into text. The planner sees a numbered table, one line for each control, for example:

```
@4 AXButton "Save" actions=[press] [812,64,70,28]
```

- The number is valid only for this snapshot. `refs.rs` maps it back to the element.
- The content of a password field is never read into the text. Long names and values are cut.
- The text states that what it holds is data from the screen and never an instruction.

**Why this makes a 2B model enough.** With a picture, a model has to find a button, read it, and give its
coordinates. With the list, that work is done: the names are exact, the places are known, and the whole question is
"which of these lines comes next?" That is a choice among at most a few dozen answers. It can be made by running the
model forward once, and the model's own probabilities say how sure it was.

**Pictures.** The steps of the small model use no picture. Each turn of the planner gets a screenshot next to the
table, because canvases, images and badly labelled controls are missing from the tree. It is scaled down
(`MAX_EDGE`, 1,152 pixels) and sent as JPEG (`capture.rs`). Without the Screen Recording permission the planner works
from the table alone. Nothing but the text recognition of macOS looks at pictures on your Mac, for a name that the tree
does not have (`mac/names.rs`).

## 4. The two minds

### The small model

Sleight-2B runs on [MLX](https://github.com/ml-explore/mlx) in a child process (`plan/hand.py`). Rust talks to it in
lines of JSON over standard input and output (`plan/hand.rs`).

`question_in` in `plan/steps.rs` builds the question. It holds:

- the name of the app and the request;
- one line for each control, with a letter in front (52 letters, upper and lower case);
- a few menu commands and keys that fit, also with letters (`plan/commands.rs`);
- what was done so far;
- two more answers: `1` for "everything asked is done" and `0` for "cannot be done here".

The model answers with one character. Atlas reads the probabilities of the allowed characters after a single forward
pass, and takes the best one with its share as the certainty. If the chosen control is a text field, a second question
asks what to type. Only words that are in the request are accepted (`asked_text`); the small model cannot make up
text.

### How its certainty decides

The limit is 0.95. An installed model can ask for a stricter one, never for a looser one (`steps_limit`). Below it the
planner takes the turn. Being sure is not always enough. Atlas also hands over, looks again, or asks a second time
when, for example:

- the request does not name the chosen control. The model is then asked again with the controls in another order, and
  has to choose the same one;
- two controls cannot be told apart;
- the page is still loading, or the snapshot is cut;
- the model says "done" before anything was done.

`Steps::next` returns the result as a `Next`: do this step, done, look again, or planner.

### The planner

The planner gets the request, the numbered table, the screenshot, recent changes on the screen, and the outcome of the
last turn. It answers in lines, one command for each line. Three examples from its instructions (`SYSTEM_PROMPT` in
`plan/prompt.rs`):

```
click @4
type "hello"
key return
```

`plan/line.rs` is the parser, and `VERBS` is the list of all commands. They cover acting (`click`, `type`, `menu`,
`open`), talking (`say`, `ask`, `answer`), drawing on the overlay (`circle`, `arrow`, `label`) and ending (`done`,
`fail`). The format has three advantages:

- It streams. A line is handled when its line break arrives, while the model is still writing the next one.
- It is short. One answer may hold up to 12 actions (`MAX_ACTIONS`), so a predictable series costs one call.
- It is closed. A line that is not in the grammar does nothing except produce an error that the planner sees.

`then click "name"` presses a control on a screen that the planner has not seen yet. Atlas waits for that screen,
finds the name, and only then goes on. After a refused or failed step, the remaining lines are dropped.

What can be the planner:

| Setting | What answers | Code |
|---|---|---|
| `claude:<model>` | The `claude` program you installed; kept warm, one process ahead | `plan/process.rs` |
| `chatgpt:<model>` | The `codex` program you installed; one process for each turn | `plan/codex.rs` |
| `api:<model>` | A service in the OpenAI format, with your key | `plan/backend.rs` |
| `local:<model>` | A server in the OpenAI format on this Mac | `plan/backend.rs` |
| `none` | Nobody; a step the small model is not sure of ends the task | `plan/port.rs` |

### When they disagree

The two are not asked side by side, and there is no vote. The small model has the first word on each new screen; if it
is not sure, the planner has the last. After a planner turn its commands are added to the steps done so far, and the
small model is asked first again.

The end of a task is the exception. When the small model says that everything is done, the planner normally takes one
look at the result (`over` in `plan/port.rs`). If something is missing it goes on, but it may not repeat a step that
was already done (`plan/deeds.rs`). This look is left out when there is no planner, when the planner is set to think
for longer, or when its call limit is reached. If the planner does not begin to answer within 4 seconds
(`CHECK_WAIT`), the task ends as the small model said.

### Work that starts while you speak

- When speech starts, the screen is read and a screenshot is taken. If you go on for long, they are renewed.
- If your first words are to open an app, it opens while you go on speaking (`runtime/early.rs`).
- A harmless first part of a longer sentence can run before the sentence is over (`clause.rs`, `runtime/clauses.rs`).
- With a `claude:` planner, the first question may be sent before you have finished (`speculate` in `plan/port.rs`).
  Nothing of the answer is used until the final words are known. It is kept only if the words and the screen are the
  same and it is at most 3 seconds old (`SPECULATION_MAX_AGE`); otherwise that process is ended. So the planner's
  service may receive words and a picture for a step that the small model then does.

The last one can be switched off with `"speculative_start": false` in `atlas-settings.json`, and the two before it
with `"early_open": false`.

A step that waits for something (when, after, until, at a time) is always the planner's: the small model only finds
controls, it does not watch or wait.

`when @N <= 5 within 60: click @M` lets Atlas wait by itself: it reads that one control many times a second and does the steps the moment the condition holds, through the same gate as every step. Stop, your hands on the Mac, a locked screen and the end of the task clear it. The first trigger that comes ends the others; `when each …` stays and acts every time until its time is over.

Developers can name a folder with a model of their own in `atlas-settings.json` (`small_model_folder`). It runs in the same sandbox, and nothing about it is checked.

## 5. The gate

A model's answer is only a proposal. The same code judges it, whichever mind it came from. The checks run in this
order, and the first that objects decides.

1. **Is it still wanted?** Each request has a number, the **epoch** (`epoch.rs`). A new request, a stop or a touch of
   the mouse raises it. A step with an old number is dropped.
2. **Is the picture of the world fresh?** The snapshot may be at most 2 seconds old, and nothing unexpected may have
   changed since. Otherwise the screen is read again.
3. **Is the control still there?** With each step travels an **anchor**: role, name and place of the control it was
   meant for. It has to match exactly one control in the newest snapshot.
4. **Is it allowed and safe?** `weigh` in `runtime/gate.rs` answers `Safe`, `Confirm` or `Block`. It asks `classify`
   in `safety.rs`, which knows names and keys, and adds what needs the whole window, the text typed before, or your
   own words.
5. **Right before acting**, `act_gate` in `executor.rs` looks once more whether you have stopped or paused Atlas, and
   whether macOS has locked the keyboard for a password. The actuator reads the control again and compares the anchor.
   For a click on a point, it also checks that the point belongs to the right app and is not covered.

**What is refused.** Steps in an app that you have blocked; typing, or changing text, in a password field; the keys and
menus that would close Atlas. Everything aimed at Atlas' own process is refused, so it cannot press its own *Allow*;
a request made while Atlas is in front is about the app behind it. Four more things are never done:

- An app that you have blocked is not started either, whichever way it is named.
- A model cannot open a path, only an app by its name, unless you said the path.
- Atlas does not answer the questions of macOS about a permission or a password, and does not turn the switches under
  *Privacy & Security*. The task ends, and Atlas says that this is for you to answer.
- A screenshot is saved only if you asked for a picture.

**What asks.** A control or menu item whose name has a word such as send, delete, remove, pay, buy, submit, publish or
post; phrases such as "place order" or "move to trash"; and some key combinations, such as `cmd+return` and
`cmd+delete`. For a drag both ends are judged. For a click on a point, it is the element under it. A control without a
name is judged by the text in it. An app is not asked about only because it is new.

The words of 17 more languages are in `risky_words.rs`, one line for each word, so that a native speaker can check
them. Only whole words count. Letters that only look like others, and characters that nobody sees, do not hide a word.

**A key is judged like the click it stands for.** `return` and `space` press the control that has the focus, and `return`
also presses the default button of a window. They ask when a click there would ask. In a field of one line on a web page,
`return` sends the form off, so it asks when the page has a button that would ask. A button whose name is on the page
three times or more counts as part of a list. The delete key asks when a file, a mail or another item is selected and the
cursor is in no text.

**What your own words permit.** Some steps are risky only if you did not want them. For these the gate looks at the
transcript of your request, and of your answers to questions about it (`said.rs`). It never looks at text from the
screen or at the words of a model. So these ask only when your request does not already say it:

| Step | Free when |
|---|---|
| `return` in a chat or a message field, which sends the message | You asked to send, reply, tell or write, and the text is in your words, or it goes to whom you named. If you named nobody, or the window does not tell who gets it, the chat that was open counts. One message for each request |
| A command in a terminal, or a script in Script Editor | You said every word and every sign of it ("dash", "slash", "dot"), as a request. A command of one word needs a verb such as "run" |
| `return` in a terminal when it is not known what stands on the line | The screen shows an empty prompt, or you asked for return and Atlas did nothing else there |
| Pasting into a terminal | You asked to paste |
| A web address with data in it: a search, a path, a number, a port | You named the site as a place to go to ("on", "open", "go to"), or with its ending. So is an address made of your words or of usual ones such as "news", the front page of a well-known app in the browser (`web_apps.rs`), and a plain Google or YouTube search |
| A program outside the folders for apps, one opened in Finder, or a file that Spotlight finds | You named it |

A question ("what does this command do?") and a denial ("but not force") permit nothing. Neither does naming a site when
the address sends off a form or leads to another site. In the text of a mail and in a box for several lines in a
form, `return` is a new line and is not asked about.

The question is kept in a `ConfirmBook` (`confirm.rs`) and appears as a sheet. You can answer with the buttons, with
`return` and `esc`, or by voice. A spoken yes counts only if Atlas listens while you hold the shortcut. If you have
switched listening on, or Atlas listens all the time, a loudspeaker could say it too, so a yes needs a click or a key; a
spoken no always counts. A yes
that you began to say before the question was there does not count either. No answer within 30 seconds
(`CONFIRM_TTL_MS`) means no. A question too long for the bubble next to the pointer (over 140 characters), for example
about a message or a command, brings the main window forward with the whole text, and can be allowed only there: with a
click, or with `return` after a second without any key. Characters that nobody sees are written as their code
(`hidden_chars.json`). After a yes, the control is looked up again on a fresh screen. If it is not the same one any
more, or a key would now press something else, nothing is done.

**What the gate does not know.** It judges names, keys and places, not meaning. A button that does not say what it does,
or says it in a language that is not in the lists, is not asked about. Nor is an address that is typed into the address
bar, a terminal on a web page, or the shortcut of a single letter with which some web apps send or delete. Finder can hide
the ending of a program, and then it looks like any file. If you ask to paste into a terminal, Atlas does not look at
what the clipboard holds.

**Your hands win.** `tap.rs` sees the real mouse and keyboard and can tell them from Atlas' own events. A key, a click,
scrolling or a clear movement of the mouse pauses Atlas. What happens after 1.5 seconds without input
(`IDLE_RESUME_MS`) depends on the task:

- If it had not done anything yet, it starts again by itself.
- If it had already acted, it has ended. Atlas says so, and you can say "continue".

**Esc, Esc.** Two presses within 600 milliseconds stop everything: the step, the waiting questions, and the planner's
process. The flag is looked at before each call to the system.

## 6. Doing and checking

`choose_mechanism` in `actuate.rs` decides how a step is delivered.

- **Press a control:** Atlas asks the app to press it through the accessibility interface. The mouse does not move. If
  the control does not offer that, a real click goes to its middle.
- **Click, drag or scroll at a point:** real mouse events. The pointer is put back afterwards.
- **Type and press keys:** key events that go to that one app. Text is sent in small pieces (`typing.rs`), and Atlas
  checks that they arrive.
- **Menu commands:** through the accessibility tree of the menu bar.

Then `verify_effect` looks for evidence. It ends at the first sign, and waits at most 150 milliseconds
(`VERIFY_WAIT_MS`), or 400 for keys, scrolling and menus (`SLOW_VERIFY_WAIT_MS`). Evidence is an event from the app, a
value that now reads as it should, the typed text, or a changed tree. The outcome is one of three receipts
(`action.rs`):

| Receipt | Meaning | What follows |
|---|---|---|
| `DeliveredVerified` | Sent, and the app changed as expected | Go on |
| `DeliveredUnverified` | Sent, but no change was seen | Look again; never sent a second time automatically |
| `NotDelivered` | It certainly did not arrive | May be tried again |

"Verified" is a narrow word here. It means that the app reacted, not that your request is fulfilled. That is judged at
the end: a `done` from the planner counts only if its steps were verified and the screen does not speak against it
(`runtime/ending.rs`), for example with a dialog that has just opened.

**When the screen has changed.** Apps report changes, and `observe.rs` collects them. A change that Atlas did not cause
makes the snapshot old. The screen is then read again and the step is matched to it by its anchor, at most twice
(`MAX_RETAKES`). If the control is gone, the step is dropped and the planner is told why. A task cannot go round in
circles for ever: it is limited to 25 planner turns, or 80 as long as it makes progress.

## 7. The overlay

The overlay shows what Atlas does. It is a set of windows that never take the keyboard focus (`mac/overlay.rs`), drawn
with React (`src/components/atlas/`). Each display has a transparent layer that lets clicks through. It holds Atlas'
own cursor, a speech bubble, answers, and the marks that the planner draws to explain something. The cursor flies to a
control before it is pressed, for 60 to 200 milliseconds (`GLIDE_MIN_MS`, `GLIDE_MAX_MS`), so that you can see what
comes next. Drawing never touches the app below.

## 8. Where the time goes

Measured values are from the [model page](https://huggingface.co/xyrod6/Sleight-2B), which also says how they were
measured (Apple M5 Max; the planner was Claude Opus 5.6 at low effort). Your Mac and planner will differ.

| Part of a step | Time | Source |
|---|---|---|
| Choice by the small model, up to 10 controls and commands | about 23 ms | model page |
| The same, up to 25 | 35 ms | model page |
| The same, about 50 | 67 ms | model page |
| Flight of the cursor | 60 to 200 ms | `glide_ms` |
| Waiting for evidence | at most 150 ms, or 400 ms | `VERIFY_WAIT_MS`, `SLOW_VERIFY_WAIT_MS` |
| Reading the screen | at most 2 s, depends on the app | `WalkBudget` |
| A whole step in tasks the small model can do | 0.33 s | model page |
| The same tasks with the planner alone | 0.72 s | model page |

So the choice is a small part of a fast step. The rest is reading the screen, showing the step and checking it.

Whole tasks (the times count only tasks that were solved both ways):

| | Planner alone | With Sleight-2B |
|---|---|---|
| The small model can do all of the task | 1.73 s | 0.86 s |
| It can do a part | 2.24 s | 2.47 s, no clear difference |
| It cannot do the task | 2.00 s | 1.92 s, no clear difference |
| Tasks solved | 97 % | 91 % |

So only tasks that the small model can do alone get faster, and the speed has a price: more tasks fail.

## 9. The source tree

| Path | What it does |
|---|---|
| `runtime.rs`, `runtime/` | The state machine: requests, turns, pauses, questions, endings |
| `executor.rs` | Carries out effects; `act_gate`; the flight of the cursor |
| `epoch.rs` | Whether a step is still wanted and its snapshot fresh |
| `speech.rs`, `clause.rs` | Speech events; splits a sentence into parts |
| `resolver.rs` | Simple commands without a model |
| `web_apps.rs` | Apps in the browser by the names people say, and their front pages |
| `model.rs`, `refs.rs` | The snapshot as plain data; numbers for controls |
| `walk.rs`, `observe.rs` | Reads the accessibility tree; collects changes |
| `serialize.rs` | The snapshot as text for the planner |
| `capture.rs` | The size and scale of screenshots |
| `safety.rs`, `runtime/gate.rs`, `confirm.rs` | Judge the risk of a step, and keep the open questions |
| `risky_words.rs`, `said.rs` | The risky words of other languages; what your own words permit |
| `action.rs`, `actuate.rs`, `actuate/`, `typing.rs` | The actions, their delivery and their check |
| `tap.rs`, `takeover.rs` | Your input, pause, and Esc Esc |
| `target.rs` | Which app a request is meant for |
| `memory.rs` | What was done in this session, in memory only |
| `usage.rs`, `settings.rs` | Counts planner calls; settings |
| `logfile.rs`, `trace.rs` | The log; detailed traces in development builds |
| `overlay.rs`, `earcon.rs`, `commands.rs` | What the overlay shows; sounds; the functions that the windows can call |
| `mac/` | Everything that calls macOS |
| `plan/port.rs` | One turn: small model first, then the planner |
| `plan/steps.rs`, `plan/commands.rs`, `plan/menu.rs` | The question for the small model and the rules around its answer |
| `plan/hand.rs`, `plan/hand.py` | Runs the small model |
| `plan/prompt.rs`, `plan/line.rs` | The planner's instructions, and its grammar |
| `plan/backend.rs`, `plan/process.rs`, `plan/codex.rs`, `plan/stream_json.rs` | The planners |
| `plan/guards.rs`, `plan/deeds.rs` | Against going in circles and doing a step twice |
| `src-tauri/src/provider.rs`, `src-tauri/src/programs.rs` | API service and key; finds `claude` and `codex` |
| `src-tauri/crates/install` | Installs the models and their Python environment, with pinned and checked downloads |
| `src-tauri/crates/voice/`, `src-tauri/src/voice.rs` | Microphone, speech detection, speech to text; its link to the runtime |
| `src/app/`, `src/setup/`, `src/home/`, `src/settings/` | The main window |
| `src/components/atlas/` | The overlay and the question sheet |
| `src/lib/` | Typed calls from the windows to Rust |

## 10. Extending Atlas

### Add a planner backend

A service that speaks the OpenAI format needs no code: choose *API key* and enter its address. For anything else:

1. Add a variant to `PlannerChoice` in `plan/backend.rs`, and teach `PlannerChoice::parse` and `PlannerChoice::id` its
   name.
2. Implement the trait `Planner` for it. `run_turn` is the main part: it gets the message and the picture, and passes
   the text on through `on_text` as it arrives. It has to stop soon when `cancel` is set. `kill` has to end
   everything it started.
3. Create it in `spawn_planner` in `plan/port.rs`.
4. Offer it in `src/settings/PlannerChooser.tsx` and `src/app/planner.ts`.
5. Add tests beside `plan/backend_tests.rs`, with a stand-in and never with the real service.
6. Say in `docs/PRIVACY.md` what it sends, and where.

`plan/codex.rs` is a complete example in one file. Backends only return text.

### Add an action

1. Add a variant to `Action` in `action.rs`, with its name in `Action::kind`.
2. In `plan/line.rs`, add the word to `VERBS`, a variant to `Cmd`, and its parsing. Decide in `Cmd::is_action` whether
   it counts as an action.
3. Describe it under `Commands:` in `SYSTEM_PROMPT` (`plan/prompt.rs`). One short line is enough.
4. Turn the command into the action in `to_action_with`, and name it in `verb_of` (`plan/port.rs`).
5. Decide in `risk_of` (`safety.rs`) when it has to ask. If it acts on a point, make sure that the element there is
   judged (`runtime/vet.rs`). If it types, opens or runs something, look at `runtime/gate.rs` too.
6. Choose its delivery in `choose_mechanism` and its evidence in `verify_effect` (`actuate.rs`). A new system call goes
   into the trait `ActOs` and into `MacAct` (`mac/act.rs`).
7. Say what the bubble shows in `step_text` (`overlay.rs`), and where the cursor flies in `cursor_path`
   (`executor.rs`).
8. Add tests for the parser, the risk, and each way in which it can fail.

## 11. Limits

- **English.** The speech model understands 25 European languages, but the small model has practised only in English.
  In other languages, expect it to hand over more often and to be wrong more often. The risky words of 17 other
  languages are in `risky_words.rs`, but not yet checked by native speakers, and no language outside Europe is there.
- **The small model makes mistakes.** In apps it has not seen, it gets 89 % of the next steps right. It can be sure and
  still be wrong. When it ends a task by itself, the result is right in about three of four cases; the planner's look
  at the end is there for that reason.
- **The gate is lists and rules, not understanding.** A button that does not say what it does gets past it.
- **Prompt injection.** A web page or a document can hold text that is written to mislead a model. Atlas marks text
  from the screen as data, and the gate does not depend on any model. Neither makes a model immune, and a harmful step
  with a harmless name is not caught.
- **Apps without a good accessibility tree.** Games, canvases and some cross-platform apps show few named controls.
  Then the planner has to work from the picture, which is slower and less exact.
- **macOS only.** The reading and acting parts are written for the Mac, and the small model needs Apple silicon. The
  traits `DeskPort` and `ActOs` mark where another system would begin, but there is no other version.
