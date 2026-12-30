<div align="center">
  <img src="public/logos/taurscribe-logo.svg" width="96" alt="Taurscribe logo" />
  <h1>Taurscribe</h1>
  <p>Dictation and meeting notes that run entirely on your own computer.</p>
</div>

<p align="center">
  <img src="assets/readme/dictation.gif" width="720" alt="Recording a dictation in Taurscribe: press record, speak, and the cleaned-up text appears at the top of the feed" />
</p>

Hold a hotkey, talk, let go. Taurscribe transcribes what you said, cleans it up, and pastes it into whatever app you're typing in. It can also record your calls in Zoom, Meet, Teams and the rest, and gives you a transcript split by speaker, a short summary and a list of action items.

Your audio and transcripts are never sent to anyone. The models run on your machine, so it works offline, on a plane, or on a laptop with no account at all. It only uses the network to download models, check for updates, and sync between your own computers if you turn that on.

It runs on macOS, Windows and Linux, and uses your GPU when it can (Metal on Macs, Vulkan elsewhere).

## Dictation

Press **Ctrl + Option** on a Mac (**Ctrl + Win** on Windows and Linux) in any app and start talking. A small pill shows up at the bottom of the screen while you speak, then the text lands where your cursor is.

<p align="center">
  <img src="assets/readme/overlay.gif" width="360" alt="The recording overlay: live waveform and timer, then Transcribing, then Pasted" />
</p>

Every dictation also goes into the feed in the main window, so you can copy it, fix it or search for it later. Fix a word once and Taurscribe can remember it for next time. You can start the next dictation while the last one is still being worked on, and they paste in order. The model unloads itself after a while if you don't use it, so it isn't holding onto memory all day. When memory runs low the overlay says so, and Taurscribe can switch to a smaller model until there's room again.

## FlowScribe: cleanup that knows what you meant

Speech recognizers write down exactly what you said, "um"s and restarts included. FlowScribe is a small language model I trained to turn that into what you meant to write:

```
you said:   um lets meet at three no wait four in the tory channel
you get:    Let's meet at 4 in the Tauri channel.
```

It drops fillers and false starts, takes your corrections ("three, no wait, four"), writes numbers, dates, emails and file paths properly, and turns "comma" or "new paragraph" into punctuation. It knows which app you're typing into, so an email comes out formatted like an email and a terminal command stays a command. Words from your dictionary get spelled your way even when the recognizer mishears them.

It never rewrites your tone or adds anything. If its output ever contains a number that wasn't in what you said, or it starts repeating itself, Taurscribe throws it away and pastes the plain transcript instead.

You can choose how much it changes: **Verbatim** (punctuation and casing only), **Clean** (the default), or **Formatted**. App profiles let you pick a different style and vocabulary for each app.

FlowScribe is a fine-tune of IBM's Granite 4.0 H 350M and is still in beta. At 366 MB it's about a quarter of the size of the version before it. The weights are on [Hugging Face](https://huggingface.co/Abdullahu5mani/FlowScribe-350M-GGUF).

<p align="center">
  <img src="assets/readme/settings-grammar.png" width="640" alt="Writing settings: FlowScribe on, the Verbatim, Clean and Formatted styles, and app profiles" />
</p>

## Meetings

When a call starts, Taurscribe notices, whether it's in the Zoom, Teams or Slack desktop app or in a browser tab. You get a banner offering to record, or you can have it record on its own. No bot joins your call.

It records your microphone and the call audio as two separate channels, so it always knows which lines are yours. You can read along while the call is going, and bookmark a moment to come back to.

<p align="center">
  <img src="assets/readme/live.png" width="720" alt="A Discord call being recorded, with the live transcript next to the list of meetings" />
</p>

When the call ends, the other side gets split by speaker. Name someone once and they're recognized by voice in later calls.

<p align="center">
  <img src="assets/readme/meetings.png" width="720" alt="The Meetings tab: a list of recorded calls and a transcript split into You, Priya and Marcus" />
</p>

<p align="center">
  <img src="assets/readme/vault.png" width="560" alt="The Speaker Vault listing people Taurscribe recognizes across calls" />
</p>

Each meeting gets a summary, and Taurscribe can look through it for action items. That's a second model I trained, Taurscribe Actions. It says who owes what and quotes the line it came from, and nothing is added to your list until you've checked it. **My tasks** collects what's yours from every meeting.

<p align="center">
  <img src="assets/readme/meeting-actions.png" width="720" alt="A meeting summary with a suggested action item for Marcus and the sentence it came from" />
</p>

It isn't only for calls. You can record a meeting in the room, import a recording you already have, or bring in a transcript from Otter, Zoom, Teams or Google Meet. Meetings can be played back, trimmed, tagged, searched, and exported as Markdown.

## Models

You download only the models you want, from the Models tab. Every download is checked against a pinned SHA-256 before it's used.

| Model | Size | Languages | Notes |
|---|---|---|---|
| **Cohere Transcribe 2** Nano / 2B | 528 MB / 2.35 GB | 14 languages, detected automatically | The recommended one. Nano is quick; the 2B makes slightly fewer mistakes but is slower. |
| **Whisper** Base / Small / Large V3 Turbo / Large V3 (OpenAI) | 186 MB / 651 MB / 2.8 GB / 4.3 GB on Apple Silicon, 57 MB / 181 MB / 547 MB / 1.1 GB elsewhere | About 100 languages | The widest language coverage. Turbo suits most people. On Apple Silicon it uses the Neural Engine for the encoder. |
| **FlowScribe** | 366 MB | English | The cleanup model above. Optional. |
| **Taurscribe Actions** | 2.54 GB | English | Finds action items in meetings. Built on Qwen3.5 4B. [Weights](https://huggingface.co/Abdullahu5mani/Taurscribe-Actions-4B-GGUF). Optional. |
| Speaker models | 28 MB + 199 MB | Any | Voiceprints (CAM++) and speaker separation (Nemotron 3) for meetings. |

Cohere runs through [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), Whisper through [whisper.cpp](https://github.com/ggerganov/whisper.cpp), and FlowScribe and Taurscribe Actions through [llama.cpp](https://github.com/ggml-org/llama.cpp). Not sure which to pick? **Test models on this computer** times the ones you've downloaded and suggests one for dictation and one for meetings.

<p align="center">
  <img src="assets/readme/settings-models.png" width="640" alt="The Models tab, with speech models to pick from and optional extras" />
</p>

## The rest of it

<p align="center">
  <img src="assets/readme/modes.gif" width="560" alt="Switching between the Mic, Meetings and Files tabs" />
</p>

- **Files.** Drop in audio or video files (WAV, MP3, M4A, FLAC, OGG and more) and get transcripts back.
- **Sync.** Keep the same meetings and dictations on all your computers, through a folder you choose. Taurscribe can set up [Syncthing](https://syncthing.net) for you, or use a Dropbox, OneDrive or Nextcloud folder you already have. Each computer keeps its own copy.
- **Dictionary and snippets.** Add names and jargon so they're spelled right, or set up text that expands from a short phrase.
- **Storage.** Keep models and recordings on an external drive if your main disk is small. There's a speed test that tells you how much slower model loading will be from that drive.
- **Backup.** Save your meetings, dictations, speakers and settings to one file, and restore it here or on another computer.
- **Claude, ChatGPT and Cursor.** Let them search your transcripts through MCP. It's read-only and off until you turn it on.
- **Command line.** The `taurscribe` command starts and stops dictation, transcribes files and reads your history.
- **Menu bar / tray icon.** It shows what Taurscribe is doing (recording, processing, a detected call) and has quick actions. You can hide it if you don't want it.
- **Startup.** Launch at login and start hidden, so the hotkey is ready without a window in your way.
- **Updates.** New versions download in the background and are checked against Taurscribe's signing key. Nothing installs while you're recording.

<p align="center">
  <img src="assets/readme/settings-storage.png" width="49%" alt="Storage settings with Models and Recordings folders and a speed test" />
  <img src="assets/readme/settings-sync.png" width="49%" alt="Sync settings, before syncing is set up" />
</p>

## Install

Download it from the [latest release](https://github.com/Abdullahu5mani/Taurscribe/releases/latest). There are installers for macOS (Apple Silicon and Intel, macOS 14 or later), Windows (x64 and ARM64) and Linux (x64 `.deb` and tarball).

The installers aren't signed with a paid certificate yet, so your computer will warn you the first time. On a Mac, open it once, then go to System Settings → Privacy & Security and click **Open Anyway**. On Windows, click **More info**, then **Run anyway**.

The first time you open it, a short setup asks what you'll use it for, recommends models that suit your computer, and walks you through the permissions it needs (microphone, and on macOS accessibility so it can paste).

<p align="center">
  <img src="assets/readme/wizard-welcome.png" width="560" alt="The first-run setup screen" />
</p>

## Building from source

You need [Rust](https://rustup.rs), [Bun](https://bun.sh), CMake, and the usual platform build tools (Xcode command line tools on macOS, Visual Studio Build Tools on Windows). The Vulkan SDK is only needed for GPU builds on Windows and Linux (`--features gpu-vulkan`).

```bash
bun install
bun run tauri dev
```

For a packaged build:

```bash
bun run build:macos      # macOS .app and .dmg
bun run build:windows    # Windows installer
```

Tests:

```bash
bun run test:native
```

Use `bun scripts/cargo-native.ts <cargo arguments>` for other native commands.
This wrapper gives Whisper and transcribe.cpp one compatible ggml build.
Direct Cargo commands omit that setup and can link incompatible inference code.

The slower tests that load real models (a JFK clip through every engine, memory leak checks, LibriSpeech accuracy) are marked `#[ignore]`. Run them with `cargo test -- --ignored`; some need model files.

If you're working on the interface, `bun run dev` and then opening `http://localhost:1420/#preview/app` shows the whole app in a normal browser with example data, no Rust build needed. That's also where the screenshots above come from.

## Thanks

Taurscribe stands on a lot of other people's work: [whisper.cpp](https://github.com/ggerganov/whisper.cpp) and [llama.cpp](https://github.com/ggml-org/llama.cpp), [transcribe.cpp](https://github.com/handy-computer/transcribe.cpp), Cohere's Transcribe, IBM's Granite and Granite Speech, the Qwen team, NVIDIA's Nemotron diarization model, 3D-Speaker's CAM++, and [Tauri](https://tauri.app).

Bug reports and ideas are welcome in [Issues](https://github.com/Abdullahu5mani/Taurscribe/issues).
