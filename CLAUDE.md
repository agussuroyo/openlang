# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

OpenLang: desktop live translation of any sound (films, Meet/Zoom/Teams, recordings, microphone). Rust workspace + Tauri 2 shell + React/TypeScript UI. macOS 26+, Windows and Linux; free and on-device on all three (Whisper + Bergamot off macOS). All UI text is English.

## Commands

The `Makefile` is the one place commands live, on every system; CI runs the same targets. On Windows run it from Git Bash.

```sh
make check                                               # fmt, clippy -D warnings, UI typecheck, eslint, prettier
make test                                                # see test notes below; ARGS=... adds cargo test arguments
make build                                               # bundles in target/release/bundle/ (C:/t on Windows)
make run / make install                                  # open the build / install it on this computer
make dev                                                 # tauri dev, Vite reloads the UI on save
make ui                                                  # npm ci (when the lockfile changed) + vite build into ui/dist
cargo test -p openlang-core --test session a_stuck       # one test by name filter
cargo test -p openlang-provider-apple -- --nocapture     # real Apple speech/translation
make conventions                                         # branch name and commit subjects; TITLE=... a PR title
```

Git: Conventional Commits, `type/kebab-name` branches, squash-merged pull requests (`CONTRIBUTING.md`). CI checks them in `.github/workflows/conventions.yml`.

On macOS, `rustup` and `cmake` come from Homebrew and are not on PATH by default; the Makefile adds them. For direct `cargo` calls: `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`.

Unplug a module: `cargo build -p openlang --no-default-features --features apple,coreaudio` (features: `apple bergamot coreaudio cpal dialogue openai whisper`). The `openlang` crate embeds `ui/dist` at compile time (`generate_context!`), so any direct `cargo` call on it needs `make ui` first; `make check`, `make test` and `make build` do that themselves.

Windows and Linux build what CI builds (`.github/workflows/ci.yml`): Linux needs `libasound2-dev libdbus-1-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libclang-dev cmake libvulkan-dev glslc` with Vulkan headers 1.3.275 or newer (Ubuntu 24.04, Debian 13; Debian 12 is too old for ggml); Windows needs the Vulkan SDK (`VULKAN_SDK`) and `make`, and its bundle ships `app/vulkan-1.dll`, built from Khronos Vulkan-Loader as CI does. Windows on ARM builds whisper.cpp with clang-cl, since ggml refuses MSVC on ARM: `CMAKE_GENERATOR=Ninja CMAKE_C_COMPILER=clang-cl CMAKE_CXX_COMPILER=clang-cl CXXFLAGS_aarch64_pc_windows_msvc=-EHsc` inside the arm64 MSVC environment, without Git Bash's `link.exe` ahead of MSVC's (the cmake crate forces `-Thost=x64` on the Visual Studio generator). CI covers macOS arm64 and x86_64, Linux x64 and arm64, Windows x64 and arm64; `check` and `bundle` run as parallel jobs sharing `.github/actions/setup`. On Windows CI builds whisper.cpp with Ninja inside the MSVC environment, so `target` stays in the workspace where the Rust cache keeps it (the Makefile's `C:/t` exists only for the Visual Studio generator's 260-character limit). Linux in Docker on this Mac: copy the source into the container first, `tauri-build` writes into `app/`; the container also needs Node 22+. CI installs Node through `actions/setup-node` in `.github/actions/setup`.

Test notes:
- Provider tests that speak real audio with macOS `say` are macOS-only (`contract::speak` exists only there). Whisper's tests without speech run everywhere. Bergamot's test needs no audio and runs everywhere; it downloads about 120 MB of models once.
- `provider-whisper/tests/realtime.rs` plays speech in real time through DeepFilterNet, Whisper, Silero and Bergamot: idle and with every core busy, under music, at low volume, a conversation of five voices with quick turns, a soft speaker and an overlap, and two languages. It fails when translation adds 600 ms, partials lag, captions go 2 s without news while someone talks, a turn loses words, or music alone becomes text. It skips itself on CI, whose virtual machines run Whisper about seven times slower than a real Mac.
- `FXTRANSLATE_REQUIRE_SIMD=1` (set in CI) fails a build that would fall back to the slow scalar translation kernel.
- The Whisper test downloads a 60 MB model to a temp dir once. It needs `cmake` and network.
- `provider-apple/tests/on_device.rs` uses `harness = false` with its own `main`. Apple Translation only makes progress while a main run loop is alive, so it runs `CFRunLoopRun` on the main thread.
- The `contract` crate is the shared provider test suite. Every provider test must call `contract::speech` / `translation` / `stops_without_audio` / `voice`. `Talk` builds test audio: turns of several voices with gaps, overlaps and levels, a soundtrack under them (`with_music`), the volume (`louder`); `latency` measures what a viewer waits for, including the longest time without a new caption and the share of each turn's words heard.

## Architecture

**Hexagonal.** `crates/core` defines domain types (`domain.rs`), small ports (`ports.rs`), the processing graph, sessions and the registry. It must never depend on an OS, UI or provider crate; `cargo tree -p openlang-core` shows this. Adapters live in `crates/audio-*` and `crates/provider-*`. Each exposes `register(&mut Registry)`. `app/src/modules.rs` is the only place modules are listed, each behind a cargo feature.

**Graph (`core/src/graph.rs`).** A session builds one typed graph per audio source:

`TransformNode` (resample to 16 kHz mono) → `VoiceNode` → `SttNode` → `TranslateNode` → `SinkNode`s. With an `Enhancer` installed the start is `TransformNode` (to its rate, 48 kHz mono) → `EnhanceNode` → `TransformNode` (16 kHz mono).

- Every node runs on its own thread behind its own queue.
- Edges are type-checked when the graph is built, and inputs must already exist, so there are no cycles.
- `QueuePolicy::Coalesce` replaces a queued partial with a newer one of the same segment; finals are never dropped. `Node::ready_at` throttles partials (`partial_interval`).
- `TranslateNode` translates finals inline and partials on its own `PartialWorker` thread with a second translator session, so a final never waits for a partial. The worker skips to the newest partial, and drops a partial whose segment's final was already emitted. Partials and finals share clause translations (`core/src/clauses.rs`): a clause is translated once and known by its words alone (volatile partials lack the final's punctuation), a final reuses the longest runs its partials translated and sends its missing ones in one call (Apple Translate costs ~0.5 s per call and answers one request at a time). The worker waits while a final is being translated.
- A node that errors or panics is reported and stopped. Other branches keep running.
- `Session::stop` drains finals but is bounded by `Graph::finish_within(STOP_LIMIT)`. Never add an unbounded wait on stop: the "Stop button does nothing" bug came from Apple Speech never finishing when no audio had arrived.

**Extending without touching the pipeline.** `session::Extension::attach` gets `Taps` (node ids for audio/transcript/translation) to add branches, such as future TTS or history. An `EventSink` receives serializable `SessionEvent`s (versioned by `EVENT_SCHEMA`). `core/tests/session.rs` shows both, using test-only nodes.

**Segments.** Providers only emit `SttUpdate { text, start, end, is_final }`. `SttNode`'s segmenter assigns `SegmentId` and revision. Partials and the final of one utterance share an id, and the UI updates the text in place by that id. The caption dims the words a partial may still rewrite (`ui/src/caption/steady.ts`): settled is what two revisions in a row agree on, whole words (characters for scripts without spaces); a final settles all.

**Realtime audio.** Audio callbacks only write to an `rtrb` ring via `realtime::AudioWriter`: no locks, allocation or logging. Lost samples are counted. A source calls `Invalidator::invalidate` on device change; the session pump then reopens the source.

**Providers.**
- `apple-bridge`: Swift (`swift/*.swift`, compiled by `build.rs` with `swiftc` into a static lib) behind a C ABI.
  - Every bridge call blocks and must run off the main thread.
  - The Swift `Gate` guarantees no callback after `ol_stt_finish` returns; Rust frees the callback box relying on that.
  - Apple STT uses `SpeechTranscriber`, falling back to `DictationTranscriber` for locales such as `id-ID`. It cannot auto-detect the language.
  - Translation uses `TranslationSession(installedSource:)` with the low-latency strategy when its pack is installed (macOS 26.4+, about 30 ms a call), otherwise high fidelity (about 0.5 s a call, one request at a time across sessions). Low-latency packs download only through SwiftUI `.translationTask` + `prepareTranslation()`: `AppleTranslator::readiness` says `NeedsDownload` while a pack is missing, and `prepare` shows the system sheet (`swift/TranslationDownload.swift`), once per pair per run (`Offers`). With Auto, a pair is known only once someone speaks: opening the translator or switching its language offers the pack on its own thread while translation goes on, and sessions reopen once an offer finished. It needs a running `NSApp`; a process without one, such as a test, skips it. The sheet also stops a bare `CFRunLoopRun`. It warms up on open.
- `core/src/auto_language.rs`: Auto language for a recognizer that cannot detect (Apple). `LanguageDetector` (Whisper base model, `provider-whisper/src/detect.rs`) hears 3 s windows on its own thread; the recognizer opens with the detected primary tag (Apple accepts `id`) and gets the waiting audio. Switching needs the same new language twice in a row (`Votes`); audio is never held for it: the old recognizer keeps hearing while the new one opens, the new one then hears again from where its language began, and its output waits until the old one has said its last words (`Current::held`). With a hint (`Detection::hint`, from `Settings::heard_language`, saved when a session stops) the recognizer opens at once in the language heard last; until the detector agrees, one sure answer replaces it. Default spoken language is Auto.
- `core/src/voice.rs`: what is speech, decided once for every recognizer. `VoiceNode` sends audio on in 32 ms frames (`voice::FRAME`), each with its chance of speech (`AudioChunk::speech`), from the registry's `VoiceDetector`: Silero v6 run by whisper.cpp (`provider-whisper/src/voice.rs`, under 1 MB, prepared at start like the other models). whisper.cpp forgets the model's state on every call, so each call hears 1 s of context and answers 128 ms (about 2 % of one core); with less, a voice over loud music is missed. `Speaking` holds between 0.5 and 0.35 so a fading word is not cut. Without a detector, or once it failed (reported once), loudness decides (`Energy`); loudness cannot tell a voice from music, which is why speech under a soundtrack used to vanish. A voice well under the music (about 6 dB) is still not heard: separating dialogue from the soundtrack first is the planned fix.
- `speech-chunks`: shared by non-streaming engines (Whisper, OpenAI-compatible). It cuts where the voice stage hears a pause (about 600 ms, or about 300 ms once someone has talked 1.5 s: turns in a conversation are 300 to 450 ms apart in the voice marks, pauses inside one speaker's sentences under 200 ms); chunks pushed without marks go through `Energy`. A slow engine never falls further behind: finals that waited are heard in one call (`merge`), and partials are skipped while a call takes longer than `partial_every`.
- `provider-openai`:
  - `location()` is `OnDevice` only for loopback URLs.
  - Keys are refused over non-loopback `http`, and redirects are disabled.
  - Network providers also require `allow_network` (`registry::check_consent`).
  - Each service is one row in `services.rs` (address, default model, extra chat JSON, speech API). Its speech and translate entries share one id, so one key in the keychain.
  - Some models refuse `temperature` or think by default (slow captions); the row's `extra` turns thinking off or down.
- `models`: the one verified download (sha256 of the stored file, gzip unpacked on the fly, a `.part` per download so two of the same file can race; a finished part never replaces the file already there, since on Windows that briefly refuses Whisper opening it). Whisper and Bergamot use it.
- `provider-whisper`: models are downloaded on demand (`models.rs`). Metal on macOS, Vulkan elsewhere; without a usable GPU whisper.cpp runs on the CPU (CPU-only is about 1 s per final on an M1 Pro, three times Metal). `.cargo/config.toml` sets `GGML_NATIVE=OFF`, so a build never targets the build machine's processor. With Auto, a session keeps one language: the first sure detection of an utterance of 3 s or more sets it, and a switch needs two (`auto_language::Votes`, shared with Apple's Auto). Detecting each utterance on its own took fast Indonesian for Malay and blanked captions while the wrong model downloaded. An utterance detected at 90 % or more as another language is heard in it at once, for meetings in several languages. A final detected at 60 % or more as another language is also heard in it, and the words Whisper is surer of are kept (mean token log probability, loops not counted): the first sentence after a video changes language was detected at 89 % and, heard in the old language, came out as nothing or as an English translation. Whisper's own no-speech guess is not used: the voice stage decides what is speech, and over music Whisper called whole right sentences silence. Partials use the whole 30 s encoder window; a shorter `audio_ctx` turned fast speech into other words. Whisper's loops ("wait, wait, wait") are cut after their first words, not dropped whole.
- `provider-bergamot`: Mozilla's Firefox Translations models run by `fxtranslate` (pure Rust plus a vendored SIMD shim) on the CPU, 20 to 80 ms per sentence, quality close to Apple Translate (FLORES chrF en-id 70.5 vs 72.9). Every model is to or from English; other pairs go through English. `src/catalog.rs` is generated by `catalog.py` from Mozilla's registry and pins every file by sha256. `fxtranslate` is patched in `vendor/fxtranslate` (`OPENLANG.md`): NEON instead of i8mm on aarch64 (i8mm crashed Apple M1), MSVC flags, `Send`. A model missing for a newly detected language downloads in the background while translation reports `ModelMissing`.
- `core/src/cpu.rs`: one `Baseline` per native library, matching how it is built. `Ggml` (Whisper): AVX2 with FMA, F16C and BMI2 on x86_64 (named in `.cargo/config.toml`), ARMv8.2 with dotprod and fp16 on aarch64. `Gemmology` (Bergamot): AVX2 on x86_64, any aarch64. Each checks before loading native code, so an older processor gets a message instead of a crash.
- `audio-coreaudio`: global Core Audio process tap + private aggregate device, excluding this process so spoken output can never be re-captured.
- `audio-dialogue`: DeepFilterNet3 through `deep-filter-rt` (pure Rust on tract, the model built in, MIT/Apache) lowers music and effects by up to 18 dB before speech is looked for, 1 to 3 % of one core, 30 ms late (compensated). Deeper takes from the voices too: a voice 6 dB under the music was heard 90 % at 18 dB, 60 % unlimited. Works at 48 kHz, so it sits before the drop to 16 kHz. A failure is reported once and the audio passes as it came. Dev builds optimize its hot crates (`Cargo.toml`), or it falls behind real time.
- `audio-cpal`: the microphone everywhere, and system audio on Windows (WASAPI loopback of the default output) and Linux (the PulseAudio monitor of the default output; PipeWire serves the same protocol, and cpal's PulseAudio host is pure Rust). Linux asks for 20 ms buffers: PulseAudio's default delivers recordings in about 2 s chunks. Off macOS a thread checks the default device once a second and invalidates on change. Loopback hears this app's own output too; it plays none today.

**Settings UI is data-driven.** Providers describe settings via `Descriptor.fields`; `ui/src/settings/views/Engines.tsx` renders them. Secrets go to the OS keychain (`settings::Keychain`), never to `settings.json`.

## App shell (`app/`)

- Windows:
  - `caption`: Subtitles on a transparent window, newest sentence only: original and translation each in a fixed two-line slot, left aligned, same size. The page asks for its height (`fit_caption`); people resize only its width. It hides itself when quiet so it never blocks clicks. Look comes from `Settings::subtitle` (`SubtitleStyle`): `ui/src/caption/style.ts` maps each field to a CSS variable, so a new option is one Rust field, one mapping line and one Settings control. `backdrop` puts the system blur behind the window (`windows::backdrop`: `HudWindow` on macOS, `Acrylic` on Windows, none on Linux) under a light tint (`--backdrop`).
  - `island`: Morph island controls. The window is resized to the island shape and grows away from the screen edge it is anchored to.
  - `settings`: created on demand, destroyed on close. A labelled sidebar; each area is one entry in `VIEWS` (`ui/src/settings/App.tsx`), shown by URL hash.
- Placement is pure geometry in `placement.rs` (multi-monitor, snap, never overlap) and has unit tests. It works in desktop units: points on macOS and Linux, pixels on Windows, where displays have their own scale (`Monitor::scale`); window sizes are points. `windows.rs` applies it. Dragging is manual (`ui/src/shared/useDrag.ts` → `drag_start/move/end`), not Tauri drag regions. `watch_displays` re-arranges when displays change or wake; while every display sleeps the monitor list is empty.
- The accessory activation policy must be set in `run()` before windows exist. Otherwise the floating windows cannot appear over other apps' full-screen spaces. `windows::float` sets the collection behaviour and level.
- Start/Stop shortcut: `Settings::hotkey` (default `hotkey::DEFAULT`, Ctrl+Alt+Shift+Space, free on every desktop), recorded in Settings > Controls. `hotkey::replace` keeps the old one when the new one is taken; a shortcut another app owns never stops the app from starting.
- Linux Wayland runs through XWayland (`GDK_BACKEND=x11`, set in `main` when unset) so windows can place themselves, stay on top and take global shortcuts.
- Identifier `dev.openlang.desktop`. `main::folders` moves settings and models from `dev.openlang.app` once; models live in the local (not roaming) data dir. The keychain service stays `dev.openlang.app`.
- `commands::platform` tells the UI the OS and which privacy pages exist (`PRIVACY`); the UI never guesses from the user agent.
- Every settings change goes through `Engine::update(|s| ...)`: read, save and the `settings` event happen under one lock, so a change built on what it read never undoes another, and an unchanged result saves nothing. Never call it on the main thread (`hotkey::replace` may need it); commands that change settings are async and use `background`. The `save` command keeps the window places and caption size the Rust side owns.
- `engine.rs` serializes start/stop through one mutex. `toggle` uses `try_lock` so presses made while start waits on a macOS permission dialog do not pile up.
- Events: `status` (to all windows), `session` (transcript/translation to `caption`, the rest to `island`), `settings`, `preview`, `edges`.

## UI (`ui/`)

- React 19 + TypeScript (strict) + Tailwind v4, built by Vite (`ui/vite.config.ts`) into `ui/dist`, one page per window (`ui/{caption,island,settings}/index.html`, the paths the Rust side opens). Dependencies stay these; no UI kit or state library. `@tauri-apps/api` must stay on the same minor as the `tauri` crate.
- Sources in `ui/src`: `shared/` (used by every window), then one folder per window. `shared/tauri.ts` is the only place that calls `invoke`/`listen`, one typed function per command; `shared/types.ts` mirrors the Rust serde shapes and names each source, so a Rust change there needs the same change here. Components get data through props and hooks, never from `@tauri-apps/api`.
- `shared/tokens.css` is the single source for colours (light and dark), radii, depth, easing, the subtitle outline and spring values ("stiffness damping"); its `@theme inline` block exposes them as Tailwind utilities (`bg-surface`, `text-muted`, `text-live`). Plain CSS per window only for what utilities cannot say (island cross-fade, caption slots, native control parts).
- Hot paths stay outside React state: caption text is written through refs by `caption/subtitles.ts` (no render per partial), island springs by `island/shape.ts` and bars by `island/bars.ts`. React state only changes on status or settings changes; the island clock re-renders only itself.
- `shared/motion.ts` is a spring engine with one rAF loop that sleeps when everything is at rest. Keep it sleeping when idle.
- `useTauriEvents` keeps the latest handlers, so they read current state without listening again, and its `ready` callback runs once every listener is in place: windows read `current`/`snapshot` there, so no event is lost in between. Effects clean up after themselves (StrictMode runs them twice in dev).
- Settings saves go through one queue in `settings/useSettings.ts`. Settings that arrive while saves are on their way (a snapshot, an echo, a window dragged or resized by the Rust side) are taken whole except the fields this window has not finished saving.
- Closing the Settings window ends the caption preview on the Rust side (`windows::show_settings`), since a closing page may never run its cleanup.
- `make check` runs `tsc -b`, ESLint (`typescript-eslint` strict, `react-hooks`) and Prettier (with the Tailwind class order plugin).
- Component motion follows https://designbookmark.com/motion. Morph island keeps its original spring values.

## macOS gotchas

- Permissions (system audio tap, microphone) are tied to the code signature. Every ad-hoc rebuild prompts again, and capture start blocks until the dialog is answered. The island then shows "Check the macOS prompt".
- `.cargo/config.toml` sets `MACOSX_DEPLOYMENT_TARGET=26.0` and the `/usr/lib/swift` rpath required by the Swift bridge.
- Translation of the first sentence after opening a session takes 2 to 3 s while the model loads; later ones take about 0.6 s.
