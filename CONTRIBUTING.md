# Contributing

Thank you for wanting to help. Small, focused changes are the easiest to accept.

## Set up

```sh
./scripts/setup.sh      # what is needed, what is missing
./scripts/dev.sh        # run from source
./scripts/check.sh      # what the automatic check runs too
```

The first build downloads the speech runtime and checks it against a pinned checksum, so it needs the internet. Without it, download the file the error names and build with `ATLAS_SPEECH_ARCHIVE=<file>`.

Useful while developing:

- `pnpm dev:mock` shows the windows in a browser with a made-up backend, without building the app.
- `./scripts/dev.sh --dev-tools` adds a typed request box for tests. It does not exist in a normal build.
- The voice tests that need the speech model are ignored by default: set `ATLAS_SPEECH_MODEL` to its folder and run them with `--ignored`.
- A run from source uses the same name, data folder and shortcut as an installed Atlas, so quit that one first. macOS may ask for the permissions for your terminal.

macOS ties the permissions to the signature of an app. A build that is not signed with a fixed certificate loses them each time it changes. `./scripts/install.sh` explains how to make a local certificate for this.

## Before you open a pull request

- `./scripts/check.sh` passes.
- A bug fix comes with a test that fails without it.
- One subject per pull request.
- No private data: no real names, addresses, home folders, keys or recordings of your own screen, not in tests either. `./scripts/privacy-scan.sh` finds the common cases (and `--app Atlas.app` checks a built app); please look yourself too.

## What fits

- **General solutions.** Atlas has no special code for a single app, website or game, except where macOS itself is different.
- **Safety stays in the code.** What asks before sending, deleting or paying must not depend on a model, and is not made weaker for speed.
- **Measured, not guessed.** For a change that should make Atlas faster or better, say how you measured it.

## Testing by hand

Atlas clicks and types for real. Try risky changes in a virtual machine or a second user account with nothing important in it.
