# Niki Agent

**One binary. No runtime. A terminal coding agent that starts instantly.**

Niki is an independent terminal coding agent written in Rust: one native
executable that runs a real agent loop, edits your files, runs commands, and puts
an approval card in front of every change. Sessions live on your disk, eleven
providers are built in, and any OpenAI-compatible endpoint works. There is no
language runtime to install, no virtual environment to create, and no packages
to resolve on first run. Linux and WSL share one archive, Windows has its own,
and macOS has one for Apple silicon and one for Intel. Each release's changes are
listed under **What changed** below.

## Install

**Linux, macOS, and WSL**

```bash
curl -fsSL https://raw.githubusercontent.com/RavaniRoshan/niki-agent/niki-agent/install/install.sh | bash
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/RavaniRoshan/niki-agent/niki-agent/install/install.ps1 | iex
```

Both verify the archive against the release's `SHA256SUMS`, install one
executable under `~/.local/niki` (`%LOCALAPPDATA%\niki` on Windows), and leave
your shell profile alone unless you pass `NIKI_SHELL=1`. On macOS the installer
picks `macos-aarch64` on Apple silicon and `macos-x86_64` on Intel.

Then:

```bash
export ANTHROPIC_API_KEY=sk-ant-...
niki
```

No key is needed to look around — `niki` boots to a working composer.

The full guides are at **<https://niki-docs.vercel.app>**.

## What changed in 2.9.0

**A prompt can carry an image.** Paste a screenshot with `Ctrl+V`, drag a file
in, paste its path, or name it with `/image <path>`; from a script,
`niki -n "…" --image shot.png` does the same thing. The composer shows where
each image sits, and a line above it names the type and size before you send.

**The tools can look at what they made.** `read_file` on an image returns the
image itself instead of decoding the bytes as text, so the model can inspect a
screenshot or a rendered chart it just wrote and fix what it sees.

PNG, JPEG, GIF and WebP are accepted, up to 20 per prompt at 5 MB each. The
type is read from the bytes, so a misnamed file is still sent correctly. A model
that cannot read images says so in one line — naming the model and the fix —
and the conversation continues; nothing is lost. Editors that speak the Agent
Client Protocol can send an image block in a prompt, and a resumed session
draws its earlier images again from the session's own media directory.

## What changed in 2.8.0

**Niki updates itself.** `niki update` reads the newest release, checks this
machine's archive against the release's `SHA256SUMS`, and replaces the running
binary in one rename — a power cut leaves either the old build or the new one,
never a half-written file. `niki update --check` says what is available and
writes nothing. Inside the app, `/update` does the same and reports the outcome
in the transcript; restart to run the new build.

Updating needs no model, no workspace and no credential, so a broken
`config.toml` cannot block the fix for it, and `NIKI_UPDATE_API` points both the
command and the app at a mirror. A version that is not newer than the running
one installs nothing, so pressing it twice costs a release check and no more.

## What changed in 2.7.0

**A job list instead of one job at a time.** `tasks` takes up to eight labelled
jobs with `depends_on` edges. Independent jobs run together, at most three at
once; a dependent waits for the label it names, and a failure skips only that
label's dependents while unrelated work still finishes. The report gives every
label a status and its answer, with each answer capped at 4 KiB and the whole
report at 32 KiB, so eight children cannot flood the conversation. A cancelled
child is marked as such rather than reported as a finished answer.

**Keys you can move.** `[keys]` in `config.toml` binds a chord to an action, so a
key your terminal cannot send can be moved somewhere it can. The action's
default chord keeps working, `Ctrl+C` and `Ctrl+D` stay fixed, and the overlay
opened by `F1` or `?` lists the chords actually in force. A bad entry stops
start-up and shows up as a failed `config` check in `niki doctor`.

**The composer finishes what you started.** While the draft is the start of a
prompt you sent earlier, the rest is drawn muted after the cursor and `Tab`
inserts it. `Enter` still sends exactly what you typed, a draft with a newline
offers no suggestion, and a suggestion over 160 characters is not offered.

**A word finds the command.** `/totals` now lists `/cost`: any word from a
command's description finds that command. Name and alias matches always rank
above description matches, queries shorter than three characters keep their
current meaning, and `Enter` never runs a command that matched only by
description.

## What changed in 2.6.0

**A long run of tool calls folds out of the answer's way.** A turn that runs a
dozen commands now keeps its newest three tool rows and folds the rest behind
one muted line that says how many are hidden. `Ctrl+E` shows every row again —
nothing is deleted either way, and `Ctrl+T` still opens the whole conversation.

**A fast answer paints once per frame.** Text that arrives between repaints is
merged before it is drawn, so a streaming answer no longer costs one full
redraw per token. The worker's event channel is bounded at 1,024 messages, so a
burst of output waits for the screen instead of growing memory without limit.
Order is unchanged: only text that arrived back to back is joined.

**The screen can be measured.** `/debug` prints the loop's own counters — mean
and last frame draw time over the newest 32 frames, the events folded into the
last frame, transcript rows, turn state and the context estimate. Every line is
a number the loop measured; nothing is estimated.

## What changed in 2.5.0

**A list that finds the command you meant.** Every list that answers a partial
word now goes through one ranked matcher: an exact name first, then a prefix, a
word boundary, a substring, letters in order (`/pln` finds `/plan`) and finally
a single typo (`/hlep` finds `/help`). The characters that matched are
highlighted in the row, the highlight stays on the row you moved to as the list
narrows instead of jumping back to the top, and a one-character query only
matches names that start with it, so `/t` no longer lists every command with a
`t` in it. Slash commands, `/threads` and file mentions share the engine.

**Undo in the composer.** `Ctrl+Z` steps back over the last run of edits and
`Ctrl+Shift+Z` — or `Alt+Z`, where the terminal does not report the shift bit —
brings it forward. A word typed in one go undoes in one press, and so does a run
of backspaces; a paste and a completion each undo as their own step. The history
is bounded so a long session cannot grow without limit, and sending or clearing
the draft ends it.

**A draft belongs to its session.** A half-written prompt is filed under the
session it was typed in, so `/new`, `/resume` and `/fork` no longer throw it away
or carry it into someone else's conversation. Switching back restores it.

## What changed in 2.4.0

**Every turn closes with one line you can read at a glance.** How it ended, how
long it took, how many tokens it spent, how many files it changed and how many
tools it ran. A failed turn says so in the error colour and names the next step,
a fact the provider did not report is left out rather than shown as a zero, and
the line is never written to the session, so a resumed conversation does not
repeat it.

**Two policy axes instead of one.** `--read-only` refuses the writes the file
tools would make, in every mode including YOLO, so an exploration session cannot
edit the tree. The model is told why, the status bar names the switch, and a
shell command still follows the mode and the allow-list, because a command is
approved as a command line rather than as a write.

**The footer can be yours.** `[status_line]` names a program that receives the
session as one JSON object on stdin — model, mode, write switch, turn, queue,
context, branch, directory, version — and prints the footer lines back. It runs
on each state change in a thread of its own, so a slow script never stalls a
frame; a superseded run is killed, output is drawn as plain text, and an empty
answer leaves the built-in footer.

**Sessions you can branch and hide.** `/fork [id]` opens a copy of a session with
its own id, so an experiment does not write over the conversation it came from,
and `/archive [id]` hides a session from the lists without deleting it.
`/recap` asks the model to summarise where the conversation stands, without
tools and without touching the history.

**Long work in the background.** A turn can start a shell command in the
background and keep working. `/ps` lists what the session started, with its state
and elapsed time, and `/stop <id>` ends one; both work while the turn is waiting
on the model.

**Trust is a question, not only a command.** A workspace that holds project
content is asked once, in the app, before its `AGENTS.md`, `.niki/hooks.json` or
skills load. The highlight starts on "Not now", so a stray Enter cannot trust a
directory, and `niki trust` still grants from the shell.

**A question can take several answers.** `request_user_input` gained
`multi_select`: `Space` marks an option, `Enter` returns every marked label in
one answer.

## What changed in 2.3.0

**Providers are set up inside the app.** `/connect` opens a catalog: pick one of
the eleven built-in providers or name a custom endpoint, paste a key, choose a
model. The key goes to `credentials.toml` beside your configuration with
owner-only permissions, and the session switches without a restart. Eleven
providers ship built in; any other OpenAI-compatible endpoint is a config block.

**The agent can read the web, with the gate in front of it.** `web_fetch` and
`web_search` are built-in tools. Both ask before the first call, like any gated
command, and `Always` covers the rest of the session. Pages are capped at 4 MiB
and the text returned is capped so one call cannot fill the context window.

**More of the session is addressable from the keyboard.** `Ctrl+N` starts a new
session, `Ctrl+R` opens the session browser, and the command list matches
loosely — prefix, then substring, then letters in order — so `/cmpct` reaches
`/compact`. `/copy`, `/editor` and `/cost` work as commands as well as chords.

**The screen says what it is doing.** A busy row above the composer shows the
elapsed clock and the interrupt key while a turn runs; a second footer line
carries key hints before the first turn and context and token counts after it; a
finished tool call gets a `✓` or `×` and `(no output)` when it printed nothing.

**Settings that are actually settings.** `/settings` lists the `[ui]` keys —
theme, motion, welcome, progress, shimmer, title — applies a change live, and
writes it back to `config.toml`. `/mcp` lists every configured MCP server with
its transport and what became of it.

**Two mistakes fixed.** A narrow terminal cut the welcome sentence mid-word; it
now wraps at word boundaries. `--root .` printed as a literal `.`; the workspace
root is resolved at start-up.

Older releases are recorded in
[`CHANGELOG.md`](https://github.com/RavaniRoshan/niki-agent/blob/niki-agent/CHANGELOG.md).
This page keeps the two most recent.

## What makes it different

**It is lean.** The composer is a single rule, not a box, and the whole client
is one native executable with no package graph behind it. The screen is drawn
by a key-driven event loop and its layout is exercised in CI against a ratatui
test backend, so a regression fails the build rather than shipping.

**It does not waste your first minute.** There is no interpreter to boot and no
import graph to warm. `niki` is a native executable.

**You choose the model.** Eleven providers have a built-in block — Anthropic,
OpenAI, Google Gemini, Ollama, OpenRouter, NVIDIA, Groq, Together, DeepSeek,
Mistral, and xAI — and any OpenAI-compatible endpoint is a config block in
`~/.niki/config.toml`. MCP servers over stdio or HTTP extend the tool set.

**It asks before it acts.** Shift+Tab cycles Manual → Auto → YOLO. There is no
classifier in this build: Manual asks for every gated command, Auto runs what
the allow-list matches and asks for the rest, and YOLO runs everything. A
workspace path boundary keeps every tool inside the root.

**Accessibility is built in, not bolted on.** Four themes with measured
contrast — body text at 4.5:1, UI glyphs at 3:1, gated in the tests. Reduced
motion and an ASCII glyph set are one environment variable each.

**Your data stays put.** Sessions, history, skills, and stored keys live in
`~/.niki`. No account and no cloud sync.

## Artifacts

| File | Platform |
| --- | --- |
| `niki-<version>-linux-x86_64.tar.gz` | Linux x86-64 and WSL |
| `niki-<version>-macos-aarch64.tar.gz` | macOS on Apple silicon |
| `niki-<version>-macos-x86_64.tar.gz` | macOS on Intel |
| `niki-<version>-windows-x86_64.zip` | Windows x86-64 |

`SHA256SUMS` covers every archive. Each archive contains the binary, both
installers, `NOTICE`, `LICENSE`, and `README.md`.

To verify by hand:

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

## Upgrading

Re-run the install command. The installer replaces the application under
`~/.local/niki` (`%LOCALAPPDATA%\niki` on Windows) and leaves `~/.niki` — your
configuration, sessions, and skills — untouched.

## Uninstalling

```bash
rm -rf ~/.local/niki          # the application
rm -rf ~/.niki                # configuration, sessions, and skills
```

Remove the `PATH` line from your shell profile if you added one.

## Attribution

Niki Agent is an independent implementation. The binary links third-party Rust
crates, each under its own licence, with the exact versions recorded in
`Cargo.lock`. The MIT licence at the repository root applies to Niki Agent; see
[`NOTICE`](https://github.com/RavaniRoshan/niki-agent/blob/niki-agent/NOTICE).
