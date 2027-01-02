# Atlas

**An open-source alternative to OpenAI's Skydive for the Mac. Say what you want done, and Atlas clicks, types and scrolls for you in the apps you already have.**

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
![macOS 15+, Apple silicon](https://img.shields.io/badge/macOS-15%2B%20%C2%B7%20Apple%20silicon-lightgrey)
[![Model: Sleight-2B](https://img.shields.io/badge/model-Sleight--2B-orange)](https://huggingface.co/xyrod6/Sleight-2B)
[![SkyBench community result for Atlas 0.1.0, job application, 3 of 3 forms](https://0xtigerclaw.github.io/skybench/pr-15-atlas-1-badge.svg)](https://0xtigerclaw.github.io/skybench/pr-15-atlas-1.html)

![Atlas](docs/images/home.png)

Most computer-use agents ask a large model about every click, so you wait after every step. Atlas splits the work: a large model of your choice plans the task, and [Sleight-2B](https://huggingface.co/xyrod6/Sleight-2B), our open small model, runs on your Mac and does the steps it is sure of in tens of milliseconds. Speech is recognised on your Mac, and nothing is sent to us.

## Get started

You need a Mac with Apple silicon and macOS 15 or later, a microphone, and about 4 GB of free disk space for the two models (more for building from source). The first build needs the internet.

```sh
git clone https://github.com/xyrod6/atlas.git
cd atlas
./scripts/setup.sh      # checks what is needed to build, and tells you what is missing
./scripts/install.sh    # builds Atlas.app and puts it into your Applications folder
```

Open Atlas. The setup takes you through five things:

1. **Permissions.** Accessibility, to read and use the controls on the screen, Screen Recording, to see what has no name, and the microphone, to hear you. From macOS 27.3 on, Accessibility is called *System & App Protection Override*, and macOS shows a warning with five points to confirm: that one permission is what lets any app click and type for you.
2. **Planner.** Connect the model that does the thinking ([your options](#choose-a-planner)).
3. **Voice.** Download the speech model (670 MB). It runs on your Mac.
4. **Fast model.** Download Sleight-2B (2.2 GB). Recommended.
5. **Try it.** Hold `ctrl+option+space`, say what you want, let go. Or choose *Always listening* and just say it, with no key at all.

![The setup](docs/images/setup.png)

Some first requests: *"open Notes and start a new note"*, *"make the text bigger"*, *"what does this button do?"*

If you build Atlas again later, macOS forgets the permissions of the old build. `./scripts/install.sh --local-identity` signs every build with the same local certificate, so they stay.

## How it works

```mermaid
flowchart LR
    you([You speak]) --> speech[Speech to text<br/>on your Mac]
    speech --> read[Atlas reads the screen<br/>as a list of controls]
    read --> small{{Sleight-2B<br/>on your Mac}}
    small -- sure --> gate
    small -- not sure --> planner[Planner<br/>the large model you chose]
    planner --> gate{Gate<br/>allowed? risky?}
    gate -- risky --> ask[Asks you]
    ask -- yes --> act
    gate -- fine --> act[Atlas does the step<br/>and checks the result]
    act --> read
```

Most computer-use agents ask a large model about every single click, so you wait after every step. Atlas reads the screen as a list of controls, the same one that screen readers use. That list is short, so a small model can pick the next step from it very quickly. The planner gets a picture of the screen as well, for what has no name.

Every step, whoever chose it, goes through the same gate, and after each step Atlas looks at what really happened.

More in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## How it compares

As documented by each project on 1 January 2027. "?" means we found no statement about it.

| | Atlas | [OpenAI Skydive](https://openai.com/index/meet-skydive/) | [Freefall](https://github.com/walidboulanouar/freefall) | [Open Skydive](https://github.com/Anil-matcha/open-skydive) | [Opensky](https://github.com/saadkamal/opensky) | [Skyfall](https://github.com/PycKamil/skyfall) |
|---|---|---|---|---|---|---|
| License | MIT | closed | MIT | MIT | MIT | MIT |
| Systems | macOS 15+, Apple silicon | macOS 26+, Windows | macOS 14+; Windows and Linux in preview | macOS 14+, Windows, Linux | macOS, Windows, Linux | macOS 27+ |
| Input | voice | voice, typed | voice, typed | voice, typed | voice, typed | voice, typed |
| Speech recognition | on the device | OpenAI's cloud | cloud by default, on the device optional | cloud by default, on the device optional | on the device by default | on the device |
| Large model | your choice, cloud or local, or none | OpenAI | your choice, cloud or local | your choice, cloud or local | your choice, cloud or local | none, local only |
| Claude plan, through Claude Code | yes | no | ? | yes | ? | no |
| ChatGPT plan | yes, through Codex | required | yes, through Codex | yes, through Codex | yes, through Codex | no |
| Own small model on the device | yes, [Sleight-2B](https://huggingface.co/xyrod6/Sleight-2B) | ? | ? | ? | ? | yes, [a tuned Gemma 4 E2B](https://huggingface.co/KamilPyc/gemma-4-E2B-skyfall-coreai) |
| Sees the screen through | the list of controls, plus a picture for the planner | live video | screenshots and controls | screenshots and controls | screenshots and controls | controls, a screenshot when needed |
| Asks first, by default | sending, deleting, paying, and risky steps you did not ask for | certain actions, such as sending a message or deleting for good | sending, deleting, paying, credentials | sending, deleting, paying, credentials | paying, sending, deleting, installing and more | in each app; irreversible actions |

Something wrong or out of date? Please open an issue.

## Numbers

### Atlas on SkyBench

[SkyBench](https://github.com/0xtigerclaw/skybench) gives an agent a made-up CV and a job application of 15 fields in Safari. A form counts only if every field is right.

| | Forms right | Median time |
|---|---|---|
| **Atlas 0.1** with Claude Opus 5.6 (low effort) | **3 of 3** | **37 s** |
| OpenAI Skydive | 3 of 3 | 24 s |
| Kalino 0.2.1 with Claude Opus 5.6 | 3 of 3 | 68 s |
| Freefall 0.3.0 with Claude Opus 5.6 | 3 of 3 | 71 s |

Atlas: our own run of SkyBench's three seeds (2, 4 and 5, once each, nobody helping) on an Apple M5 Max on 1 January 2027, listed by SkyBench as a community result ([result page](https://0xtigerclaw.github.io/skybench/pr-15-atlas-1.html)). The instruction was spoken to Atlas, which is about 14 of the 37 seconds. In this task the planner chose every step; Sleight-2B was installed and passed them on. The other rows are from SkyBench's Mac study of December 2026, on other hardware.

Atlas has not been run on Realtime-Bench yet.

### Sleight-2B, the small model inside Atlas

These are [our own tests](https://huggingface.co/xyrod6/Sleight-2B) of version 0.3, the one Atlas installs, in the format the model was trained on. They count **single steps, not whole tasks**.

| Single steps | |
|---|---|
| Right next step, in apps it has practised | 95 % |
| Right next step, in apps it has never seen | 89 % |
| Right spot in a screenshot, in Mac apps it has not practised | 65 % |
| Time to decide a step (median, Apple M5 Max, about 50 controls) | 67 ms |

Finding the right button, in 1,469 requests on screens of real Mac apps: Sleight-2B 94 %, [Skyfall 1.1](https://huggingface.co/KamilPyc/gemma-4-E2B-skyfall-coreai) 70 %, Qwen3.5-2B (the model we started from) 32 %. Our own test, written in Sleight-2B's format, which favours it. It compares models on single clicks, not the apps.

### What the small model brings, and what it costs

Whole tasks in Atlas, also our own test, with Claude Opus 5.6 at low effort as the planner:

| | Planner alone | With Sleight-2B |
|---|---|---|
| Tasks solved | 97 % | 91 % |
| Calls to the planner | 100 % | 76 % |
| Typical time, when Sleight-2B can do the whole task | 1.73 s | 0.86 s |

So tasks that the small model can do alone take half the time, and a quarter of the planner calls are saved. The price: more tasks fail, because it sometimes thinks too early that it is done. Where it can do only a part of a task, or none, there was no clear difference in time. You can switch it off in the settings.

<details>
<summary><b>Public benchmarks of the other apps</b></summary>

[Realtime-Bench 1.5](https://realtimeagents.org/leaderboard/): 15 timed tasks, three attempts each (read on 1 January 2027).

| Agent | Model | Attempts solved | Tasks solved 3 of 3 | Time per step |
|---|---|---|---|---|
| [Bloodfall](https://github.com/rchasman/blood-fall) | GPT-6.3-Astra Fast + Opus 5.5 Fast + Jev 1.16 | 66.7 % | 53.3 % | 2.27 s |
| [Personal Agent OS](https://github.com/coderexpert123/personal-agent-os) | Opus 5.5 + Opus 5.6 + Jev 1.16 | 57.8 % | 46.7 % | 2.43 s |
| OpenAI Skydive | OpenAI | 46.7 % | 33.3 % | 2.16 s |
| [FlashCUA](https://github.com/Pranjal2041/FlashCUA) | DeepSeek-V4.1-Flash-1214 | 46.7 % | 26.7 % | 0.94 s |
| Freefall | GPT-6.3-Astra | 11.1 % | 6.7 % | 2.12 s |
| Open Skydive | GPT-6.3-Astra | 11.1 % | 6.7 % | 2.21 s |

[SkyBench](https://github.com/0xtigerclaw/skybench), Mac study, December 2026: three job applications of 15 fields, each right only if every field is. Skydive 3 of 3, median 24 s. Kalino 0.2.1 with Claude Opus 5.6: 3 of 3, 68 s. Freefall 0.3.0 with Claude Opus 5.6: 3 of 3, 71 s.

[Skydive Game Bench 2.0](https://github.com/waple0820/skydive-game-bench), 28 December 2026: 65 browser games that do not wait, 130 points at most. Skydive 90.4, Glide 39.2, NanoSkydive 25.2, Opensky 21.2, Freefall 12.8, Open Skydive 9.1.

</details>

## Choose a planner

| | What you need | Good to know |
|---|---|---|
| **Your Claude subscription** | [Claude Code](https://code.claude.com/docs/en/setup), installed and signed in by you | Atlas runs your own, unchanged `claude` program. It never asks for your login and never sees it. Check that [your plan's terms](https://code.claude.com/docs/en/legal-and-compliance) allow this use; an API key is the clear-cut way. |
| **Your ChatGPT plan** | [Codex](https://github.com/openai/codex), installed and signed in by you | Through your own `codex` program. It answers in one piece, so steps take longer than with Claude Code. A Codex version newer than the last one checked is refused until Atlas is updated. |
| **An API key** | A key from OpenAI, Anthropic, OpenRouter or any OpenAI-compatible service | The key is kept in the macOS Keychain. |
| **A model on your Mac** | A local server that speaks the OpenAI format, such as LM Studio, Ollama or llama.cpp | Nothing leaves your Mac. It has to be a capable model that understands pictures. Only servers on this Mac are accepted. |
| **None** | Just Sleight-2B | Simple tasks only. Nothing leaves your Mac. |

You can change it at any time in the settings.

## You stay in charge

- **It asks before anything risky.** A button whose name says that it sends, deletes, pays, publishes or submits needs your yes. So does a risky step that you did not ask for: a command in a terminal, a chat message, a link that carries data, a program from an unusual folder. Text on the screen never counts as your request.
- **Your hands win.** Touch the mouse or the keyboard and Atlas stops acting. Press `esc` twice to end a task at once.
- **You set the limits.** Allow or block single apps in the settings. Atlas does not type into password fields, cannot use its own windows, and never answers the permission and password dialogs of macOS.
- **You know what leaves your Mac.** With a planner in the cloud: your request, the controls of the app in front and a picture of the screen, to the service you chose and nobody else. With a local planner or none: nothing. [What goes where](docs/PRIVACY.md).

Atlas can still make mistakes, and a web page or a document could contain text that tries to mislead it. [What it guards against, and what it cannot](SECURITY.md). Don't leave it alone with anything you can't undo.

## For developers

```sh
./scripts/dev.sh        # run Atlas from source
./scripts/check.sh      # format, lint and all tests
```

- [Architecture](docs/ARCHITECTURE.md): the parts and the way of a step
- [Contributing](CONTRIBUTING.md)
- [Privacy](docs/PRIVACY.md) and [security](SECURITY.md)
- [Voice](docs/VOICE.md)

Built with [Tauri](https://tauri.app), Rust and React. The small model runs on [MLX](https://github.com/ml-explore/mlx), speech recognition on [sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) with NVIDIA's Parakeet v3.

## License

Atlas is under the [MIT license](LICENSE). Sleight-2B is a separate download under Apache-2.0. The licenses of the other models and libraries it uses are in the [third-party notices](THIRD-PARTY-NOTICES.md).

Atlas is an independent project. It is not affiliated with OpenAI, Anthropic or any of the projects named here, and product names belong to their owners.
