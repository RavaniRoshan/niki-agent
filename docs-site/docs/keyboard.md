<!--
  Mirrored from docs/niki/KEYMAP.md by docs-site/scripts/sync-docs.mjs.
  Do not edit this copy: edit the source file and run `npm run sync`.
  source-sha256: 7452091531b12930f6b13bd6f5259c0f9be69745228d10a1f9411c95cce88cb9
-->
# Niki Agent -- Keymap

These are the keys the shipped full-screen app acts on. The table is maintained
by hand from the key handler in `rust/crates/niki-tui-live/src/app.rs`; a key
that appears in the help overlay but does nothing in the app is listed at the
end rather than described as working.

## App keys

These apply when no dialog is open.

| Key | Action |
| --- | --- |
| `Enter` | Send the prompt. While a turn runs, queue it for when that turn ends. |
| `Alt+Enter` | Insert a newline. While a turn runs, steer that turn with the draft instead. |
| `Ctrl+Enter` | Steer the running turn, when the terminal reports the chord. |
| `Shift+Enter` | Insert a newline instead of sending. |
| `Tab` | Put the highlighted slash command in the draft, when the command list is open. |
| `Esc` | Close the command list first; then clear a non-empty draft; with an empty draft, stop the running turn. A second `Esc` within two seconds of the first restores the last prompt. |
| `Ctrl+C` | Close an open dialog and stop the running turn. It does not leave the app. |
| `Ctrl+D` | Leave the app. |
| `Ctrl+E` | Show every tool row in the transcript, or fold each run of more than three back to its newest three. Nothing is lost either way: the rows stay in the conversation and `Ctrl+T` opens all of it. |
| `Ctrl+G` | Open the draft in `$VISUAL`, then `$EDITOR`, then `vi` (`notepad` on Windows). What you save replaces the draft. |
| `Ctrl+N` | Start a fresh session in place: clears the transcript and the queue, and asks for approvals again. |
| `Ctrl+R` | Open the session browser, the same list `/threads` draws. |
| `Ctrl+T` | Open the whole conversation in a scrollable overlay: `Up`/`Down`, `PageUp`/`PageDown`, `Home`/`End`, `Esc` closes. |
| `Ctrl+V` | Attach the image on the clipboard to the next prompt. |
| `Ctrl+Y` | Copy the newest answer to the terminal clipboard (OSC 52). `NIKI_NO_CLIPBOARD=1` turns it off. |
| `F1` | Open the key list. `?` does the same from an empty composer. |
| `Ctrl+Z` | Undo the last run of edits in the draft. A word typed in one go, or a run of backspaces, comes back in one press. |
| `Ctrl+Shift+Z` / `Alt+Z` | Redo the last undone run. `Alt+Z` is there for terminals that do not report the shift bit with `Ctrl`. |
| `Shift+Tab` | Cycle Manual, Auto and YOLO. |
| `?` | Open the key list, when the composer is empty. |
| `PageUp` / `PageDown` | Scroll the transcript one page. |
| `Up` / `Down` | Move the command-list highlight while it is open, take a queued prompt back into an empty composer while a turn runs, recall older prompts in an empty composer, and otherwise move the cursor between lines. |
| `Home` / `End` | Move the cursor to the start or end of its line. |
| `Backspace` / `Delete` | Delete the character before or after the cursor. |
| Mouse wheel | Scroll the transcript. |

A modal is answered before the app keys: while a dialog is open, every key goes
to it except `Ctrl+C` (close it and cancel the turn) and `Ctrl+D` (leave the
app).

## Remapping keys

A `[keys]` table in `config.toml` adds a chord to an action. The action's own
chord keeps working, so an override is another way in, not a replacement.

```toml
[keys]
"f2" = "sessions"
"ctrl+q" = "transcript"
```

The action names are `cancel`, `quit`, `new`, `sessions`, `transcript`,
`copy`, `image`, `tools`, `editor`, `help` and `mode`. A chord is written the way the
help overlay spells it: `f1` to `f12`, a single character, or a combination of
`ctrl`, `shift` and `alt` joined by `+`. Quote a chord that contains `+`: TOML
reads an unquoted `ctrl+r` as a syntax error.

`Ctrl+C` and `Ctrl+D` are fixed. Neither the app nor a `[keys]` entry moves
them, and both keep working while a dialog is open.

A bad entry stops start-up with a line naming the problem, and `niki doctor`
reports the same problem as a failed `config` check:

```text
keys: "f2": unknown action `teleport`
```

## Composer

| Key | What it does |
| --- | --- |
| `Enter` | Send the prompt. While a turn runs, queue it for when that turn ends. |
| `Alt+Enter` | Insert a newline. While a turn runs, steer that turn with the draft instead. |
| `Ctrl+Enter` | Steer the running turn, when the terminal reports the chord. |
| `Shift+Enter` | Insert a newline. |
| `Left` / `Right` | Move the cursor one character. |
| `Up` / `Down` | Move the cursor between lines, or recall an earlier prompt when the composer is empty. |
| `Home` / `End` | Move the cursor to the start or end of its line. |
| `Backspace` / `Delete` | Delete before or after the cursor. |
| `Esc` | Close the command list if it is open; otherwise clear the draft first; a further press stops the running turn. A second `Esc` within two seconds of the first, with an empty composer, restores the last prompt. |
| `Ctrl+Y` | Copy the newest answer. |
| `Ctrl+V` | Attach the image on the clipboard. The chip `[image #1: shot.png]` joins the draft; `Backspace` over it drops it. |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo or redo the draft. Sending or clearing the draft ends the undo history. |

An unsent draft belongs to the session it was typed in: `/new`, `/resume`
and `/fork` file it away and bring back whatever you had typed in the session
they open, and a session with nothing typed starts with an empty composer.
Drafts are kept for the run of the app, not across launches.

Bracketed paste is enabled, so a multi-line paste arrives as one paste and is
inserted literally. A paste never sends the prompt. A line that starts with `/`
is a slash command; it is submitted with `Enter` like any other line.

While a turn runs, `Enter` does not send: it queues the prompt. Each queued
prompt is drawn under the transcript in a dim `queued:` row, the status bar
counts them (`queued 2`), and the first one is sent when the turn ends. A
cancelled turn (`Esc`, `Ctrl+C`) and `/clear` or `/quit` discard the queue.

`Alt+Enter` while a turn runs hands the draft to that turn instead of queueing
it: the model reads it on its next request, inside the same turn, so no second
turn starts. The line is shown in the transcript as a prompt.

`Esc` `Esc` on an empty composer restores the last prompt to the composer and
drops it, with the answer it got, from the view and from the model's history.
The saved session is left alone, so `/resume` still shows that turn.

A line that starts with `!` runs locally and never reaches the model. The
command goes through the same policy a `shell` tool call does: YOLO runs it,
Auto runs it when the shell allow-list permits, and Manual asks first. A line
with nothing after the `!` does nothing.

Accepted prompts are appended to `$NIKI_HOME/history.jsonl` (falling back to
`$HOME/.niki`), one JSON string per line; slash commands and blank prompts are
not recorded, and a line that no longer parses is skipped. `Up` in an empty
composer walks the file backwards, `Down` returns toward the draft.

An image reaches the prompt three ways: `Ctrl+V` reads the clipboard, a paste
whose whole text is one or more image paths (a dragged file arrives this way on
most terminals) attaches the file, and `/image <path>` attaches it by name. The
composer shows `[image #1: shot.png]` where the image sits in the text and the
row above the composer spells out the type and size. `Backspace` over a chip
drops it, and `Esc` forgetting the draft forgets its images too. A prompt with
images is not queued behind a running turn, because the images belong to that
one send.

## Approval prompt

The prompt appears when the policy asks about a shell command, a file write,
or a gated MCP tool. The body names the exact command, or the absolute path a
write would land on and whether it resolves inside the workspace.

| Key | Answer |
| --- | --- |
| `y` / `a` | Allow this once. |
| `s` | Allow for this session. A shell rule records the program and the exact line; a later command that chains, redirects or substitutes another command still asks. A write rule covers the tool but re-checks the workspace boundary on every call. `/clear` and a new session drop every session rule. |
| `d` / `n` | Refuse. |
| `Esc` | Refuse. There is no way to leave the prompt unanswered. |
| `Up` / `Left` / `Shift+Tab` | Move the highlight up. |
| `Down` / `Right` / `Tab` | Move the highlight down. |
| `Enter` | Take the highlighted choice. The first is "Allow this once". |

Closing the prompt without an answer counts as a refusal, so the turn never
waits on a question nobody answered.

## Read-only sessions

`niki --read-only` refuses the writes `write_file` and `edit_file` would make,
in every mode including YOLO, so no write prompt is even opened for them; the
model gets a tool result that names the switch. The status bar draws
`read-only` beside the mode for the whole session. Reads are unaffected, and a
shell command still follows the mode and the allow-list, because a command is
approved as a command line rather than as a write.

## Question prompt

The model opens this with `request_user_input`. The body shows the question,
how many choices there are and whether one answer or any number is expected. A
question whose arguments set `multi_select` lets you mark several options; one
whose arguments set `allow_freeform` adds a row you can type into.

| Key | What it does |
| --- | --- |
| `Up` / `Down` | Move the highlight through the options and the free-text row. `Left`/`Right` and `Tab`/`Shift+Tab` work too. |
| `Space` | Mark or unmark the highlighted option when the question allows several answers. |
| `Enter` | Return the marked options, the highlighted option, or the text typed on the free-text row. |
| Printable characters | Type an answer on the free-text row, when the question allows one. `q` is text, never a close key. |
| `Backspace` | Delete a typed character. |
| `PageUp` / `PageDown` | Scroll a long question; the options stay on screen. |
| `Esc` | Cancel. The model is told the question was cancelled and the turn continues. |

## Help overlay

Opened with `?` on an empty composer, or with `/help`. The top of the box is a
key map in three columns -- Compose, Session and Transcript -- followed by the
slash commands with a one-line summary each.

The map folds to two columns when three stop fitting, and to one column in a
narrow terminal, so whole chords stay readable down to a phone over ssh. The
closing hint is pinned to the last row of the box, so it stays visible when the
body scrolls past the bottom of the terminal.

| Key | What it does |
| --- | --- |
| `Esc`, `?`, `q` | Close the overlay. |
| `Up` / `Down` | Scroll one line. |
| `PageUp` / `PageDown` | Scroll ten lines. |

## Model picker

Opened with `/model`.

| Key | What it does |
| --- | --- |
| `Up`, `k` | Move the highlight up. |
| `Down`, `j` | Move the highlight down. |
| `Home` / `End` | Jump to the first or last model. |
| `Enter` | Switch to the highlighted model. |
| `Esc` | Close without changing the model. |

## Session browser

Opened with `/threads`.

| Key | What it does |
| --- | --- |
| `Up`, `k` | Move the highlight up. |
| `Down`, `j` | Move the highlight down. |
| `Home` / `End` | Jump to the first or last session. |
| `Backspace` | Remove the last filter character. |
| `Enter` | Resume the highlighted session, as `/resume <id>` does. |
| `Esc` | Close without changing anything. |

Typing filters the list case-insensitively by preview, cwd or id. Because `j`
and `k` move the highlight, type `J` or `K` to filter for those letters. A
session with no prompt previews as `(no prompt)`.

## Keys the help overlay lists that do nothing

The Session column lists `Ctrl+Shift+P` (`Slash command`). The shipped app does
not act on that chord; type `/` in the composer instead.

One binding remains in the widget registry but is no longer drawn in the map,
and it does nothing in this build: `Ctrl+O` (tool output).

## Connect a provider

Opened with `/connect`. The list holds every provider the product ships, then
`Custom endpoint` for anything OpenAI-compatible the list does not name.

| Key | What it does |
| --- | --- |
| `Up`, `k` | Move the highlight up. |
| `Down`, `j` | Move the highlight down. |
| `Home` / `End` | Jump to the first or last row. |
| `Enter` | Take the highlighted row and move to the next step. |
| `Esc` | Step back one stage; on the list, close. |

The walk is endpoint (custom rows only), key, model. A shipped provider that
needs no credential skips the key step. On the key step `Enter` with an empty
field means "use the environment variable"; on a custom endpoint it means the
endpoint is keyless. The key is written to `credentials.toml` beside the
configuration with owner-only permissions, and never to `config.toml`. The
model becomes `[models].default` and the session switches to it immediately.

## Slash commands

Type these in the composer. `/help` lists the same set. The list under the
composer matches loosely: a prefix first, then a name that contains the letters,
then a name whose letters appear in order, so `/cmpct` reaches `/compact`.

| Command | What it does |
| --- | --- |
| `/archive` | Hide a saved session from the lists — this one by default — and, when it was this one, start fresh. Nothing is deleted; `niki sessions archive --undo` restores it. |
| `/auto` | Switch to Auto approval mode without restarting. |
| `/clear` | Start a fresh session and empty the view. |
| `/compact` | Fold older rows out of the view; the session store keeps them. |
| `/connect` | Add a provider: pick one, paste its key, name a model. The key lands in `credentials.toml`, the model in `config.toml`. |
| `/context` | Show the conversation's size and the session's token total. |
| `/diff` | Show the working tree's staged, unstaged and untracked changes; `/diff staged`, `/diff unstaged`, `/diff untracked` narrow it. |
| `/export` | Write the session to `niki-<id>.md` in the workspace, or to a path you give. |
| `/fork` | Copy a saved session — this one by default — and open the copy, so an experiment does not write over the conversation it came from. |
| `/help` | This list. `/keys` is an alias. |
| `/init` | Write a starter `AGENTS.md` when the workspace has none. |
| `/image` | Attach an image by path; with no argument, list the images already attached. `/img` is an alias. |
| `/manual` | Switch to Manual approval mode without restarting. |
| `/model` | Choose a model, or name one with `/model provider:model`. |
| `/new` | Start a fresh session; the same reset `/clear` performs, under the name people reach for. |
| `/ps` | List the background shell commands this session started: id, state, how long it has run and the command line. |
| `/quit` | Leave the app. `/exit` is an alias. |
| `/recap` | Summarise the conversation so far in a few sentences, written by the model. It is one notice row; nothing is added to the conversation. |
| `/rename` | Name the current session; with no argument, report the current name. |
| `/resume` | List saved sessions, or resume one by id or one-based index. |
| `/skills` | List the skills discovery found. |
| `/stop` | Ask one background process to end: `/stop 2` for the id `/ps` printed. A process that already finished says so. |
| `/theme` | Choose a palette, or cycle to the next one. |
| `/threads` | Browse saved sessions and resume the one you choose. |
| `/tools` | List the registered tools. |
| `/version` | Show the version. |
| `/yolo` | Switch to YOLO approval mode without restarting. |

`/compact` asks the model to fold older turns into a summary, then keeps the
newest rows in the view. The session store keeps the original rows, so a
`/resume` shows the uncompressed record.

`/resume` redraws the selected session on screen. This build does not replay
the resumed session into the model's context.

A turn can start a shell command with `background: true` on the `shell` tool.
The turn returns at once with the process id, and the command keeps running
while the conversation continues; `/ps` and `/stop` work while a turn is
waiting on the model. Output goes nowhere because no turn is waiting for it,
and the process ends when the app closes.

## Themes

`/theme` cycles the four palettes; `/theme <name>` selects one. The names are
`niki`, `high-contrast`, `colorblind`, and `mono`; the aliases `dark`,
`default`, `light`, `colour-blind`, `monochrome`, `grey` and `gray` resolve to
the same palettes. `[ui].theme` sets the startup palette.

`NIKI_ASCII=1` draws the app with ASCII characters only.
`NIKI_REDUCED_MOTION=1` stops the spinner without changing the layout.

---

Source: [`docs/niki/KEYMAP.md`](https://github.com/RavaniRoshan/niki-agent/blob/niki-agent/docs/niki/KEYMAP.md) in the Niki Agent repository.
