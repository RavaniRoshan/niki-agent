# Product Hunt launch kit

Everything needed to submit Niki Agent to Product Hunt. Copy below is written to
match shipped behaviour; check it against `CHANGELOG.md` before a launch and
never claim a feature that is still under "Known gaps".

## Listing

**Name:** Niki Agent

**Release the listing points to:** `v2.10.0` (not tagged yet; the listing copy
below describes it and must not go live before the tag does)

**Tagline (57 of 60 chars):** A coding agent you can review and steer, in your terminal

**Headline for the gallery and the first slide:** Watch what your coding agent
changes, and steer it while it works.

**Short description (under 260 chars):**

> Niki edits code from your terminal and shows every change beside the
> conversation, hunk by hunk, while it works. Point at a line to steer it
> mid-turn, undo a turn in one command. One native binary, eleven providers,
> no account.

**Topics:** Developer Tools · Artificial Intelligence · Open Source · Productivity

**Links:**

- Website: https://niki-site.vercel.app
- Docs: https://niki-docs.vercel.app
- GitHub: https://github.com/RavaniRoshan/niki-agent
- Download: https://niki-site.vercel.app/download
- Changelog: https://niki-site.vercel.app/changelog

**Gallery order and captions (to be re-captured from 2.10.0):**

1. A 20-second loop: a change appears in the change view, one hunk is pinned,
   `Alt+Enter` steers a correction, the turn fixes it. Caption: *See it. Point
   at it. Steer it.*
2. The change view beside the conversation: files, hunks marked `agent` or
   `pre-existing`, and a check with its real exit code. Caption: *Every change,
   as it happens.*
3. The approval card on a shell command. Caption: *Nothing runs unasked.*
4. `/undo` putting a turn back, with a file the person edited left alone.
   Caption: *Undo a turn. Your edits stay.*
5. Install and a first answer from a free local model (Ollama). Caption: *One
   line to install. Free to try.*
6. Thumbnail.

The 2.4.0 slides in `gallery/` predate the change view and must not be the ones
that go live.

## Maker comment

> I built Niki because I kept losing track of what my coding agent had changed.
> It would edit six files while I was reading the second, and by the time it
> said "done" the only way to know what happened was to read a diff from
> scratch.
>
> So Niki puts the change next to the conversation while it happens. Every file
> the turn touches, every hunk, marked as the agent's or as code that was
> already there, and every test run with its real exit code. When something
> looks wrong, pin that hunk and type the correction: `Alt+Enter` sends it into
> the turn that is still running. If the whole turn went the wrong way, `/undo`
> puts the files back and leaves alone anything you edited since.
>
> The rest is what I wanted from a daily tool: one native binary with nothing
> to install behind it, eleven providers built in (including free local models
> through Ollama), an approval card before commands and writes, and sessions
> that stay on your disk. No account, no telemetry.
>
> What I would love from you: run it on a real task and tell me the moment you
> wanted to stop it or redirect it. Did the change view show you that moment in
> time?

## First comment

> Install (Linux, WSL, macOS):
>
> ```
> curl -fsSL https://raw.githubusercontent.com/RavaniRoshan/niki-agent/niki-agent/install/install.sh | bash
> ```
>
> Windows:
>
> ```
> irm https://raw.githubusercontent.com/RavaniRoshan/niki-agent/niki-agent/install/install.ps1 | iex
> ```
>
> Then run `niki` and press `F4` for the change view. Free ways to try it: a
> local model with Ollama (`niki --model ollama:qwen2.5-coder:7b`), or a
> free-tier key from Groq or NVIDIA through `/connect`.
>
> Docs: https://niki-docs.vercel.app. Known gaps and how to report something:
> https://niki-docs.vercel.app/beta. MIT licensed:
> https://github.com/RavaniRoshan/niki-agent

## FAQ

**Is it free?**
The client is MIT licensed. You pay your model provider directly, or run a
local model with Ollama for nothing. There is no subscription and no account.

**What do I need to run it?**
A 64-bit Linux, macOS, or Windows machine, or WSL. No interpreter, Node, or
package manager. Build from source with Rust 1.85+ if your platform has no archive.

**Which models work?**
Eleven providers are built in, including local Ollama. Any OpenAI-compatible
gateway works as a `[providers.<name>]` block in `~/.niki/config.toml`.

**Does it send telemetry?**
No. Requests go to your model provider, the MCP servers you configure, a page a
web tool fetches after you approve it, and GitHub's release API when you run
`niki update`. Nothing else.

**Where are my sessions?**
In a SQLite database under `~/.niki`. `NIKI_HOME` moves the whole tree. Nothing
is uploaded.

**Is it a sandbox?**
On Linux, `--sandbox restricted` runs shell commands inside bubblewrap: only the
workspace is writable, there is no network, and API keys and credential files
are hidden. On macOS and Windows, approval modes decide what asks before it
runs but do not constrain an approved command; use a container or a dedicated
user when you need a hard boundary.

**How is this different from other terminal agents?**
You see the change while it happens, beside the conversation, and you can steer
a specific hunk into the running turn. It is one native binary, and `/undo`
never overwrites your own later edits. The README's "Why this one" table is the
short version.

**What is still missing?**
The restricted sandbox is Linux-only. The macOS Intel and Windows archives are
built, checksummed and start-up tested, and their tests run in CI, but a full
turn has not been exercised on them. The public roadmap is issue #114, and the
beta page lists the same gaps.

## Day-of checklist

Before submitting:

- [ ] `niki --version` and the README badge match the newest tag.
- [ ] `CHANGELOG.md` has an entry for that tag.
- [ ] Both install one-liners were run into a fresh `HOME` on Linux.
- [ ] The gallery images are the current UI: re-captured from the 2.10.0
      session, change view and steering included.
- [ ] The site and docs are deployed and the beta/changelog links resolve.
- [ ] The repo About line and topics match the listing.
- [ ] A test issue submitted through the beta form reaches the right label.

On launch day:

- [ ] Submit after 12:01 a.m. Pacific; the day starts there.
- [ ] Post the maker comment immediately; it is the first thing a visitor reads.
- [ ] Reply to every comment in the first four hours, in the thread, as the maker.
- [ ] Share the listing once on each channel you actually use; no more.
- [ ] Collect every bug report into an issue the same day, with the version line.

After launch:

- [ ] Tag the release notes with what launch week changed.
- [ ] Move shipped roadmap items from "Next" to "Shipped" on issue #114.
- [ ] Update this file if the listing copy changed during the day.

## Timing

Product Hunt opens a launch day at 00:00 Pacific and ranks on the votes and
comments collected while the listing is live. The day you pick matters less than
being present for it: a Tuesday pins you against the strongest weekly slate, and
a Friday wastes the weekend when nobody is browsing.

The date is **Tuesday, 2026-12-15, 00:00 America/Los_Angeles** (08:00 UTC). It
moved from 2026-12-08 on 2026-12-02 because the release the listing describes
was not tagged and the gallery predated the change view; a first launch is the
only one you get on that product.

Gates before the date is booked:

- [ ] The release the listing links to (`v2.10.0`) is tagged, and every
      archive installs.
- [ ] The site, docs, changelog, and download pages are deployed from it.
- [ ] The gallery images show that release, not an earlier build.
- [x] The Product Hunt account is connected to the MCP server (below) so the
      draft can be created and scheduled without a browser form.

## Booked

The listing was filled and submitted through the MCP server on 2026-11-27:

- Launch ID `1333841`, status `scheduled`, `launchDate` 2026-12-15 at 00:00
  America/Los_Angeles (moved from 2026-12-08 on 2026-12-02). The tagline and
  gallery on the listing are still the 2.4.0 ones until the release ships.
- Edit it before launch day at https://www.producthunt.com/posts/niki-agent/edit
  (media and the investor-questions section are the editable parts).
- Tags: Developer Tools, Artificial Intelligence, Open Source, plus GitHub from
  the product links. Categories: AI Coding Agents, Command Line Tools, Terminals.
- The maker comment in this file was posted and pinned by the submission.

Launch-day clock, Pacific:

| Time | What happens |
| --- | --- |
| 00:00 | Listing goes live. Post the maker comment immediately. |
| 00:00–04:00 | Every comment answered in-thread, by the maker. These hours decide the rank. |
| 11:00 | One share per channel you actually use; no reminders, no vote asks. |
| 23:59 | Day closes. Reply to the last comments the next morning. |

## Submitting through the Product Hunt MCP server

`https://mcp.producthunt.com/mcp` is a streamable-HTTP MCP server with the launch
tools built in. It answers unauthenticated calls with
`Connect your Product Hunt account to use this tool`, so the account has to be
connected once through OAuth; after that the flow below runs unattended.

The tools, in order:

| Step | Tool | What it does |
| --- | --- | --- |
| 1 | `get_launch_context` | Composer limits, whether the date is free, and the account's eligibility. |
| 2 | `start_launch` | Creates the private draft for `https://github.com/RavaniRoshan/niki-agent` (a new product). |
| 3 | `update_launch` | Fills tagline, description, topics, links, and makers from this file. |
| 4 | `prepare_launch_asset` | Stages the thumbnail and gallery from a public URL, then attaches them by asset id. |
| 5 | `submit_launch` | Schedules the draft for its launch date. Two calls: the first returns a preview and a token, the second submits it. |

Values the composer accepts, recorded after the first real fill, because the
tool descriptions do not carry them: `update_launch` takes `changes` and
`expected_revision`, not `values`; `additionalLinks` is a list of URL strings;
`topics` and `categories` are numeric IDs that `get_launch_context` returns when
asked with `topic` or `category` (Developer Tools `267`, Artificial
Intelligence `268`, Open Source `89`; AI Coding Agents `88`, Command Line Tools
`827`, Terminals `464`).

`launch/ph-launch.mjs` drives those calls over the same endpoint with the bearer
token from `PRODUCT_HUNT_TOKEN`, and reads only until `--submit` is passed:

```bash
export PRODUCT_HUNT_TOKEN=$(node launch/ph-token.mjs)   # refreshes when expired
node launch/ph-launch.mjs --check 2026-12-15        # limits and date availability
node launch/ph-launch.mjs --draft values.json       # create the draft
node launch/ph-launch.mjs --assets <id> <url> ...    # stage thumbnail, then gallery
node launch/ph-launch.mjs --submit <id>              # preview, then schedule
```

`values.json` keys must match the `editable_fields` that `--check` returns; an
empty draft is fine and can be filled later. Images are staged from public URLs,
so the gallery has to be on the default branch first:

```
https://raw.githubusercontent.com/RavaniRoshan/niki-agent/niki-agent/launch/gallery/01-hero.png
```

The draft does not move the date; the server schedules a submitted launch for its
`launchDate`, which is set from the values it already has when `--submit` runs.
