# Voice

Hold `ctrl+option+space`, say what you want, let go. Or let Atlas listen all the time and just say it: *"open Notes"*.

- **It stays on your Mac.** Speech is turned into text by a model that runs here ([Parakeet v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3) by NVIDIA, CC BY 4.0, about 670 MB). The sound is never written to disk and never sent anywhere. The text of your request can reach your planner, see [what goes where](PRIVACY.md).
- **The microphone is open only while you talk.** Atlas shows it on the screen. In *Settings › Voice* you can also choose *press once to listen, once more to stop*, or to listen all the time without any key. Then Atlas takes what sounds like a request and leaves the rest alone; if it reacts to talk in the room, you can have it react only to sentences that begin with its name. It does not listen while the Mac sleeps or is locked. Every sentence it hears then goes to your planner, which decides whether it was a request: see [what goes where](PRIVACY.md).
- **Up to three minutes at a time.** Atlas then goes on with what it heard until then.
- **Memory.** The speech model takes about 1.1 GB while Atlas is switched on.
- **Languages.** The speech model understands 25 European languages. The small step model has practised in English; requests in other languages lean more on the planner.
