# Launch assets

This directory holds the product-launch material. Nothing here is referenced by
the `niki` binary or by the installers.

| Path | What it is |
| --- | --- |
| `product-hunt.md` | Listing copy, maker comment, FAQ, timing, the MCP submission flow, and the day-of checklist |
| `ph-launch.mjs` | Creates the draft, stages assets, and schedules the launch through the Product Hunt MCP server |
| `ph-token.mjs` | Prints a live bearer token, refreshing the stored one from its refresh token |
| `gallery/2.10.0/` | The current gallery: six 1270×760 slides and `00-loop.gif`, captured from the 2.10.0 binary |
| `gallery/capture/` | `scenario.py` and `compose.py`, which rebuild the gallery from a real binary |
| `gallery/01-hero.png` … `04-proof.png` | The earlier 1270×760 gallery, captured from a 2.4.0 session |
| `gallery/thumbnail-240.png` | 240×240 listing thumbnail |

## Reaching the Product Hunt server

`https://mcp.producthunt.com/mcp` needs a bearer token; unauthenticated calls
answer `Connect your Product Hunt account to use this tool`. The token store is
`~/.config/niki/producthunt.json` (mode `600`), written by a `launches:write`
authorization and refreshed in place by `ph-token.mjs` — the refresh token
outlives the one-hour access token, so a launch-day call never needs a browser.

```bash
node launch/ph-token.mjs                    # prints a live token, refreshing if needed
PRODUCT_HUNT_TOKEN=$(node launch/ph-token.mjs) node launch/ph-launch.mjs --show <launch_id>
```

`--show` is the status command: it prints the listing values, the prepared
assets, the account assessment, and the edit URL. `--check` reports composer
limits and whether a date is free, but answers "launched recently" once a launch
exists for the URL, so `--show` is the one to use after submitting.

Any MCP client can reach the same server: give it a `producthunt` entry whose
bearer token comes from `PRODUCT_HUNT_TOKEN`, start it with that variable set,
and the tools appear as `mcp__producthunt__*`.

## Rebuilding the gallery

Every terminal in the gallery is a real frame from the shipped binary, not a
mock. `launch/gallery/capture/` rebuilds the whole set:

```bash
cd rust && cargo build --release -p niki --bin niki && cd ..
python3 launch/gallery/capture/scenario.py   # drive the binary, capture frames
python3 launch/gallery/capture/compose.py    # lay out the six slides
python3 launch/gallery/capture/compose.py loop  # the animated loop (needs ffmpeg)
cp /tmp/niki-gallery/out/0* launch/gallery/<version>/
```

`scenario.py` starts a loopback OpenAI-compatible server that answers like a
model would (a read, two edits, a test run, a summary, and two different
takes), then drives `niki` in a 100×34 tmux pane through `tmux send-keys`: a
prompt, the shell approval, the change view (`Alt+W`, `Alt+C`), a pinned hunk
(`Alt+P`, `Alt+A`), `/undo` with one file the person edited since, and
`/takes` with two real headless takes. Each beat is `tmux capture-pane -e`.
`compose.py` turns the SGR colours into spans, so the palette is the app's
own, lays each frame into the 1270×760 card and screenshots it with headless
Chromium (`NIKI_CHROMIUM` picks one). The version on each card is the
capturing binary's `--version`.

The thumbnail is a 240×240 wordmark tile on the same background and does not
change between releases.

## Rules for this copy

- Match shipped behaviour. Features under "Known gaps" never appear as shipped.
- No comparison that names another product. Say what Niki does, not what it is
  like.
- The install commands and version numbers must match `install/install.sh` and
  the newest tag.
