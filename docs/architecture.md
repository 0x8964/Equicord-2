# Architecture

How Equicord for Discord Phoenix is put together, for someone about to change it. Paths without a crate in front are under `crates/equicord-loader/src/`.

## The problem

Discord Phoenix is Discord's native desktop client. The UI, the state and the networking are Rust, compiled ahead of time into one binary, and the UI is drawn with GPUI. There is no web app and no JavaScript bundle, so nothing can be patched as source the way Equicord does it for the normal Discord app.

So Equicord here does four things:

1. Get a library into the Phoenix process.
2. Find the functions it needs in the machine code.
3. Hook or patch them.
4. Offer plugins and a settings UI on top of that.

Addresses move with every Phoenix build. Nothing in the loader is a fixed address. Everything is found again at every start.

## The pieces

| Path | What it is |
|---|---|
| `crates/equicord-loader` | The mod. A `cdylib` named `equicord` (`equicord.dll`, `libequicord.so`, `libequicord.dylib`) that runs inside the Discord process. |
| `crates/equicord-inject` | The launcher and installer. Starts Phoenix with the library, or installs it on Windows. |
| `crates/equicord-repatch` | Phoenix packaging (`discord-packaging.json`) and the Windows load-config flag. Shared by the loader and `equicord-inject`. |
| `crates/discord-types` | Discord's own types and values (ids, enums, routes, gateway names), named after Phoenix's. It depends on nothing in the workspace, so the loader, the tools and the tests can all use it. |
| `plugins/` | The built-in plugins in TypeScript, and `bundle.ts`, which bundles them into `dist/plugins`. `plugins/shared/` holds helpers for the built-in plugins. It has no `index.ts` of its own (`bundle.ts` only takes `plugins/<name>/index.ts`) and is bundled into each plugin that imports it. `plugins/shared/discord/` is the one home for Discord's values and payload types, and fills in the gateway and REST typings of `equicord.d.ts`. |
| `tools/equicord-devkit` | A workbench for finding things in a Phoenix binary, as a GUI and as an MCP server. Its own workspace. |
| `tools/equicord-images` | Fetches the newest Phoenix image of each platform and runs the locator tests against them. Its own workspace. |
| `scripts/` | Platform helpers and notes. |

The two tools are separate workspaces on purpose. Their GUI, download and TLS dependencies must not end up in the library that is loaded into Discord.

## Getting into the process

`crates/equicord-inject/src/main.rs` has one way in per platform.

- **Windows.** Without arguments it starts `Discord.exe` suspended, queues a `LoadLibraryW` of `equicord.dll` on the main thread with `QueueUserAPC` and resumes it. With `--install` it copies the loader next to `Discord.exe` as `version.dll` and sets one bit in the load flags of `Discord.exe`, without which Windows would not load a `version.dll` from the app folder. The old value is kept in `equicord-loadcfg.bak` and `--uninstall` puts it back. `proxy.rs` makes the loader a working `version.dll`: it exports every function of the real one and forwards each call to System32. A named mutex per process keeps a second copy of the loader idle.
- **Linux.** `LD_PRELOAD`. The library's constructor attaches only when the executable is named `discord-phoenix` or `DiscordDevelopment`, or is the `runtime_executable` of the `discord-packaging.json` next to it, so helper processes and everything else that inherits the variable are left alone. `scripts/check-linux-loader.sh` checks the names.
- **macOS.** The shipped app uses the hardened runtime, which ignores `DYLD_INSERT_LIBRARIES`. The injector copies the app to `~/Applications/Equicord Phoenix.app`, writes the variable into the copy's `Info.plist`, signs the copy ad hoc and starts it. Phoenix can start itself a second time with its allocator settings, so the constructor skips the first image and attaches in the one that stays.

Stable, PTB and Canary switched to Phoenix run from a `phoenix-<version>` folder, and an update goes into a new one that is named in `install-state/phoenix.toml`. `patches/repatch/` watches that file and patches the new folder the way the Equilotl installer does, before Phoenix restarts into it.

On Windows the injector checks the standalone Phoenix directory first. For launcher installations it reads the same `next` version as the update watcher. An unreadable record, an invalid version or a missing selected executable stops selection. Only installations without a record use the newest usable numeric directory. Before starting a process or installing branding, direct launch compares any local `version.dll` with the selected loader and stops on a mismatch.

## What happens at attach

`lib.rs` holds the entry points (`DllMain` on Windows, a constructor elsewhere) and `on_attach`, which runs before Phoenix's own code does:

1. Read the host image (`utils/image.rs`) and restore the answers saved for this build from `cache/locate-<build>.bin`.
2. Open the access gate (`patches/gate.rs`) and apply the patches that built-in plugins declare (`patches/declared.rs`). These have to be in place before Phoenix runs.
3. Install the hooks: gateway, REST, typing, notifications, messages, the event gate of NoTrack and the settings sidebar. Which of them run depends on the platform, see the `cfg` lines in `on_attach`.
4. On a background thread: write one status line per step to the log, run the hook self-test, start the plugin engine and the updater, prepare the GPUI controls, and save the located answers for the next start.

Every step returns a status line that says where it landed or why it was skipped. A step that cannot find its target turns that one feature off. It never guesses.

## Locating code

`utils/image.rs` is the reader for the loaded image (PE, ELF or Mach-O, x86-64 or arm64). Its queries are the anchors everything else is built from:

- `find`: where a string or byte sequence is.
- `lea_refs`, `call_refs`, `pointer_refs`: the code that loads an address, calls a function or stores a pointer to it.
- `column_refs`, `functions_at_column`: the code that refers to a panic `Location` with a given source file and column. Rust leaves these in release builds, and they name the function they came from.
- `function_start`, `function_bounds`, `calls_in`: the function around an address, and the calls inside it.

A locator combines these until exactly one candidate is left, and returns an error that names the anchor when there are none or several. `patches/typing.rs` is a short complete example, `components/gpui/locate.rs` the largest one. [AGENTS.md](../AGENTS.md#locating-phoenix-code-avoid-hex-patterns) says why hex patterns are the last resort.

The answers are kept per build, so the second start of the same build does not search again. `utils/arguments.rs` reads how many arguments a function takes, so a hook is refused when its detour would not forward all of them.

## Hooks and patches

- `utils/hook.rs`: trampoline hooks. `Hook::install` moves the first instructions of the target into a trampoline, fixes up what was relative, and writes a jump to the detour over the entry. x86-64 goes through iced-x86, arm64 through the small decoder in `utils/arm64.rs`. An entry it cannot move safely is refused.
- `utils/sys.rs`: the per-OS part. Finding the host image, allocating executable memory near the target, and `write_code`, the one function that writes into Phoenix's code.
- `patches/`: one file per hooked or patched Phoenix behavior. The usual shape is a `locate` step, an `install` that returns the status line, and a locator test.
- `patches/declared.rs`: the patches a plugin declares in its manifest. It keeps the original bytes of every site and puts them back when the plugin is turned off.

The user-area account-controls pair builder is not required when the separately located account-control and row-child builders pass their own argument-forwarding checks. In that case, plugin buttons use those typed 4-argument and 2-argument insertion hooks, and the pair builder stays unhooked. If those inline hooks are unavailable, the pair builder is used only when its full 8-argument forwarding check succeeds. A refusal is reported rather than forcing the detour through a different ABI.

### Isolating FontLoader

The computed-style font path updates the GPUI `Style` returned by the located resolver. QuickCSS can override that computed family, `font-size`, `font-weight`, `font-style` and `line-height` on matched and descendant surfaces when their `Style` fields are uniquely located. `font-family` writes inline `SharedString` values up to 23 bytes or interned static `SharedString` values up to 128 bytes. On x86-64, FontLoader installs `TextSystem::resolve_font` only after validating the code reference, argument forwarding and hook entry. On Windows the two-word result uses a hidden output pointer in RCX. RDX carries the text system and R8 the borrowed font. The locator checks the result stores and the 48-byte stride in the fallback loop. Each lookup uses a temporary font that preserves the source attributes and leaves the original family and its ownership intact. `EQUICORD_DISABLE_FONT_LOADER=1` disables it. Inside the `resolve_font` detour, inline, static and `Arc<str>` font family strings for UI and display faces (including `.SystemUIFont`, `gg sans` and `ABC Ginto`) are resolved through the ordered fallback stack while preserving emoji, icon and monospace code faces. The Phoenix 2.0.101989 Windows image was checked read-only: the resolver, `TextSystem::add_fonts`, allocator, registration wrapper, computed `font_family`, `font_size`, `font_weight`, `font_style` and `line_height` fields were uniquely located, and the x86-64 argument-forwarding checks passed (`letter_spacing` is absent from `TextStyleRefinement` on this build). This still needs a live visual and ownership check. Theme fonts download validated `.ttf` and `.otf` faces from `@font-face` rules and Google Fonts, resolve `local(...)` aliases, register them with `TextSystem::add_fonts` when that call and its allocator are located, and wake up the workspace when downloads finish. `EQUICORD_DISABLE_THEME_FONTS=1` turns that path off. Theme changes invalidate the font generation and redraw native surfaces when registration and the active TextSystem are available. ARM64 font resolution and registration remain unsupported until their ABI is independently validated. A hook status line proves only that installation succeeded, not that a live visual change has been checked.

The FontLoader resolver hook currently refuses arm64 images until its argument-forwarding validation supports that ABI. The other Equicord components still install.

## Plugins

- TypeScript plugins live in `plugins/<name>/index.ts`. `plugins/bundle.ts` bundles each one into a single file in `dist/plugins`, with the manifest written as a comment header. `crates/equicord-loader/build.rs` embeds those files into the library.
- `bridge/` runs them in QuickJS on one thread of its own (`equicord-js`). `bridge/mod.rs` parses the headers and owns the task queue, `bridge/engine.rs` owns the runtime, with a memory limit, a stack limit and a time limit per task. `bridge/prelude.js` builds the `equicord` object a plugin sees.
- `api/` is what that object reaches: gateway events (`gateway.rs`), Discord's REST API through Phoenix's own HTTP client (`rest.rs`), cached users (`users.rs`), toasts (`notifications.rs`) and the settings store (`settings_model.rs`).
- A hook that asks plugins before Phoenix goes on (`gatewayBefore`, `onBeforeMessageSend`) holds a Phoenix thread. It waits up to 100 ms for ordinary events and 1500 ms for `READY` and `READY_SUPPLEMENTAL`. On timeout Phoenix gets the original data.
- During session startup, queued input and other priority tasks can run between plugins handling `READY` or `READY_SUPPLEMENTAL`. Use `onReady()` and `onReadySupplemental()` to refresh from the stores without copying or parsing the session payload in QuickJS. A gateway listener for that event or a wildcard still receives the payload.
- On Windows x86-64, the input hook only serializes keyboard events with subscribers in the foreground process. Keydown, keyup, modifier and window reset notifications share the interceptors' priority queue so the next shortcut sees the previous release. RandomVoice gets first refusal for recording and configured shortcuts. An eligible RecentDMSwitcher cycle handles Ctrl+Tab before ChannelTabs. The keyboard helper remembers the initial key across repeats and leaves printable Ctrl+Alt input to Phoenix for AltGr. Focus checks run on observed input events and cannot identify the focused text field.
- `plugins/` (inside the loader) has the native plugins written in Rust (NoTrack, the devtools switch, the build expiry patch) and `natives.rs`, the registry of Rust functions a TypeScript plugin imports from `@utils/native`.
- `equicord.ui.extensions.counts()` keeps its per-slot registration counts and adds process diagnostics: currently enabled plugins (native and script) and running script plugins, cumulative failed plugin actions and unsupported requests, and declarative component/composer-button construction or insertion into a GPUI element tree. The `rendered` count does not confirm that an element was visible or painted. Composer-button changes notify the last rendered composer view, falling back to a workspace redraw before that view is known.
- Only a build with the `dev` feature reads plugins from disk. Any file in that folder runs as code inside Discord, so a normal build ignores it.

[plugins.md](plugins.md) is the guide for writing one.

## Settings UI

Phoenix draws with GPUI, so the settings pages are GPUI elements built by calling Phoenix's own constructors.

- `components/gpui/` finds those constructors and layouts in the image (`locate.rs`) and wraps them: divs, text, switches, buttons, modals, dropdowns (`mod.rs`, `modal.rs`, `widgets.rs`).
- `components/settings/mod.rs` adds the Equicord section to the settings sidebar. `components/settings/tabs/` has one file per page: Equicord, Plugins, Updater, Changelog, Cloud, Backup & Restore and Startup Timings.
- `components/theme_engine.rs` hooks Phoenix's `ManaTheme::current` so the colour tokens translated from enabled CSS themes and QuickCSS become the native GPUI palette. Changes invalidate the palette cache, update theme font registration and opted-in FontLoader state, redraw native surfaces and the workspace, and dispatch `equicord:themes-change` to running plugins.

## Files on disk

The loader keeps everything in one folder: `%LOCALAPPDATA%\Equicord` on Windows, `$XDG_DATA_HOME/equicord` or `~/.local/share/equicord` on Linux and macOS. `EQUICORD_HOME` overrides it, which is how the tests get a folder of their own.

| Path | What |
|---|---|
| `equicord.log` | One line per thing the loader did, with the process id and a timestamp |
| `settings/` | The settings store |
| `plugins-data/` | One JSON file per plugin, for `Storage` from `@api/Storage` |
| `cache/` | The located answers of the current Phoenix build |
| `plugins/` | Plugins loaded from disk, read by dev builds only |

## Tests

- Unit tests sit next to the code in a `tests` module. The engine tests in `bridge/tests.rs` run real plugins in a real QuickJS runtime.
- Locator tests load a real Phoenix binary from disk and compare what they find with the pins in `crates/equicord-loader/tests/pins/<platform>-<build>.txt`. `utils/pins.rs` reads and writes those files, and in a survey run prints what a build without a file holds. See [CONTRIBUTING.md](../CONTRIBUTING.md#locator-tests).
- `scripts/check-linux-loader.sh` starts stand-in executables through the injector and checks from the log that the loader attached only where it should.
