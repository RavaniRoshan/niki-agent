# Launch assets

This directory holds the product-launch material. Nothing here is referenced by
the `niki` binary or by the installers.

| Path | What it is |
| --- | --- |
| `product-hunt.md` | Listing copy, maker comment, FAQ, timing, the MCP submission flow, and the day-of checklist |
| `ph-launch.mjs` | Creates the draft, stages assets, and schedules the launch through the Product Hunt MCP server |
| `ph-token.mjs` | Prints a live bearer token, refreshing the stored one from its refresh token |
| `gallery/01-hero.png` … `04-proof.png` | 1270×760 gallery images, captured from a 2.4.0 session |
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

For the same server inside the client, `~/.kimi-code/mcp.json` holds a
`producthunt` entry that names `PRODUCT_HUNT_TOKEN` as its bearer source. Start a
session with that variable set and the tools appear as
`mcp__producthunt__*`; otherwise run `/mcp-config login producthunt` once in the
TUI to authorize through the browser.

## Rebuilding the gallery

The terminal inside each slide is a real frame from the shipped binary, not a
mock. Reproduce it like this:

1. Build the release binary (`cargo build --release -p niki --bin niki`) and run
   a loopback OpenAI-compatible server that answers with `read_file`, then
   `edit_file`, then `shell`, then one paragraph of text. `niki-smoke` carries
   such a server if you need a starting point.
2. Point a throwaway `NIKI_HOME` at it and run `niki` in a tmux pane of
   100 columns by 34 rows with `TERM=tmux-256color` and `NO_COLOR` unset, in a
   workspace whose path collapses under `HOME` so the welcome block prints
   `~/app`.
3. Type one prompt, then answer each card with `y`. Capture `tmux capture-pane
   -e -p` at the welcome screen, at the write card, at the shell card, and after
   the closing line.
4. Lay each frame into the 1270×760 canvas: window card 760×474 at x 72, y 143,
   copy column at x 872, background `#12131b`. Convert the SGR runs to spans
   (`color` and `background`) so the palette is the app's own, then screenshot
   the page in a headless browser at 1270×760.

The thumbnail is a 240×240 wordmark tile on the same background and does not
change between releases.

## Rules for this copy

- Match shipped behaviour. Features under "Known gaps" never appear as shipped.
- No comparison that names another product. Say what Niki does, not what it is
  like.
- The install commands and version numbers must match `install/install.sh` and
  the newest tag.
