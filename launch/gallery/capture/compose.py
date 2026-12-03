#!/usr/bin/env python3
"""Lay captured frames into 1270x760 gallery cards and screenshot them.

Each slide is a real `tmux capture-pane -e` frame from scenario.py. The SGR
colours become spans, so the palette on the card is the app's own; nothing in
the terminal area is drawn by hand.
"""

import html
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
WORK = Path(os.environ.get("GALLERY_WORK", "/tmp/niki-gallery"))
FRAMES = WORK / "frames"
OUT = WORK / "out"
NIKI = Path(os.environ.get("NIKI_BIN", REPO / "rust/target/release/niki"))
# The version of the binary that drew the frames, not of the checkout.
VERSION = subprocess.run([str(NIKI), "--version"], capture_output=True, text=True, check=True).stdout.split()[-1]


def chrome():
    """A headless Chromium: NIKI_CHROMIUM, one on PATH, or Playwright's."""
    if os.environ.get("NIKI_CHROMIUM"):
        return Path(os.environ["NIKI_CHROMIUM"])
    candidates = sorted(
        (Path.home() / ".cache/ms-playwright").glob("chromium-*/chrome-linux*/chrome"), reverse=True
    )
    candidates += [
        Path(found)
        for name in ("chromium", "chromium-browser", "google-chrome", "chrome")
        if (found := shutil.which(name))
    ]
    if not candidates:
        raise SystemExit("no Chromium found; set NIKI_CHROMIUM")
    return candidates[0]

DEFAULT_FG = "#e6e7ec"
DEFAULT_BG = "#101014"

SLIDES = [
    {
        "file": "01-see-it",
        "frame": "06-changes",
        "eyebrow": "01 — SEE IT",
        "title": "Every change, beside the conversation",
        "body": "Press <kbd>F4</kbd> or <kbd>Alt+C</kbd>. Each file the turn touched, each hunk "
        "marked as the agent's or already there, and the checks with their real exit codes.",
    },
    {
        "file": "02-steer-it",
        "frame": "08-steer-draft",
        "eyebrow": "02 — STEER IT",
        "title": "Point at a hunk, say what to change",
        "body": "<kbd>Alt+P</kbd> pins the hunk, <kbd>Alt+A</kbd> puts it in your next line. "
        "<kbd>Enter</kbd> sends it next; while a turn runs, <kbd>Alt+Enter</kbd> steers it in.",
    },
    {
        "file": "03-nothing-unasked",
        "frame": "03-shell-card",
        "eyebrow": "03 — NOTHING UNASKED",
        "title": "Commands wait for your answer",
        "body": "The card names the exact command. Allow it once, for the session, or refuse; "
        "the model is told what you decided and the turn goes on.",
    },
    {
        "file": "04-undo",
        "frame": "09-undo",
        "eyebrow": "04 — UNDO A TURN",
        "title": "Put it back. Your edits stay.",
        "body": "<kbd>/undo</kbd> restores the files the last turn changed and leaves alone any "
        "file you edited since. The next prompt tells the model.",
    },
    {
        "file": "05-takes",
        "frame": "10-takes",
        "eyebrow": "05 — TRY IT TWICE",
        "title": "Run two takes, keep the better one",
        "body": "<kbd>/takes</kbd> runs a prompt in separate git worktrees. Compare them, then "
        "<kbd>/takes keep 2</kbd> applies one, only if your tree has not moved.",
    },
    {
        "file": "06-start",
        "frame": "01-welcome",
        "eyebrow": "06 — ONE BINARY",
        "title": "Install in one line, free to try",
        "body": "<code>curl -fsSL …/install.sh | bash</code>, then <kbd>niki</kbd>. Bring a key "
        "for the model you use, or run a local model with Ollama at no cost.",
    },
]

SGR = re.compile(r"\x1b\[([0-9;]*)m")


def spans(line):
    """One captured line as HTML spans."""
    fg = bg = None
    bold = italic = underline = reverse = dim = False
    out = []
    pos = 0

    def emit(text):
        if not text:
            return
        f, b = fg or DEFAULT_FG, bg
        if reverse:
            f, b = (bg or DEFAULT_BG), (fg or DEFAULT_FG)
        style = [f"color:{f}"]
        if b:
            style.append(f"background:{b}")
        if bold:
            style.append("font-weight:700")
        if italic:
            style.append("font-style:italic")
        if underline:
            style.append("text-decoration:underline")
        if dim:
            style.append("opacity:.6")
        out.append(f'<span style="{";".join(style)}">{html.escape(text)}</span>')

    for match in SGR.finditer(line):
        emit(line[pos : match.start()])
        pos = match.end()
        params = [int(p) if p else 0 for p in match.group(1).split(";")] if match.group(1) else [0]
        i = 0
        while i < len(params):
            p = params[i]
            if p == 0:
                fg = bg = None
                bold = italic = underline = reverse = dim = False
            elif p == 1:
                bold = True
            elif p == 2:
                dim = True
            elif p == 3:
                italic = True
            elif p == 4:
                underline = True
            elif p == 7:
                reverse = True
            elif p == 22:
                bold = dim = False
            elif p == 23:
                italic = False
            elif p == 24:
                underline = False
            elif p == 27:
                reverse = False
            elif p == 39:
                fg = None
            elif p == 49:
                bg = None
            elif p in (38, 48) and i + 4 < len(params) + 1 and params[i + 1] == 2:
                color = "#{:02x}{:02x}{:02x}".format(*params[i + 2 : i + 5])
                if p == 38:
                    fg = color
                else:
                    bg = color
                i += 4
            elif p in (38, 48) and params[i + 1] == 5:
                i += 2
            i += 1
    emit(line[pos:])
    return "".join(out)


def page(slide):
    lines = (FRAMES / f"{slide['frame']}.ans").read_text().split("\n")[:34]
    terminal = "\n".join(spans(line) for line in lines)
    return f"""<!doctype html><html><head><meta charset="utf-8"><style>
html,body{{margin:0;width:1270px;height:760px;overflow:hidden}}
body{{background:#12131b;font-family:Ubuntu,'DejaVu Sans',sans-serif;
 background-image:linear-gradient(rgba(255,255,255,.025) 1px,transparent 1px),
 linear-gradient(90deg,rgba(255,255,255,.025) 1px,transparent 1px);background-size:48px 48px}}
.card{{position:absolute;left:72px;top:104px;width:750px;border-radius:10px;
 background:{DEFAULT_BG};border:1px solid #2a2d3a;box-shadow:0 30px 80px rgba(0,0,0,.55);overflow:hidden}}
.bar{{height:26px;display:flex;align-items:center;gap:7px;padding:0 12px;border-bottom:1px solid #22252f;
 font:11.5px 'JetBrains Mono',monospace;color:#6b7280}}
.dot{{width:9px;height:9px;border-radius:50%;background:#2c2f3b}}
.bar span{{margin-left:10px}}
pre{{margin:0;padding:9px 12px 11px;font:12px/1.2 'JetBrains Mono','DejaVu Sans Mono',monospace;
 letter-spacing:0;color:{DEFAULT_FG};white-space:pre;
 font-variant-ligatures:none;font-feature-settings:'liga' 0,'calt' 0}}
.copy{{position:absolute;left:872px;top:122px;width:330px;color:#aab0bd}}
.eyebrow{{font:600 11.5px 'JetBrains Mono',monospace;letter-spacing:.14em;color:#8ec7ff}}
h1{{margin:18px 0 16px;font:700 32px/1.14 Ubuntu,sans-serif;color:#f3f4f7;letter-spacing:-.01em}}
p{{margin:0;font:15px/1.6 Ubuntu,sans-serif}}
kbd,code{{font:12.5px 'JetBrains Mono',monospace;font-variant-ligatures:none;background:#1b1c22;border:1px solid #2f3340;
 border-radius:4px;padding:1px 5px;color:#e6e7ec}}
.rule{{margin:26px 0 14px;width:44px;height:2px;background:#8ec7ff}}
.foot{{font:11px 'JetBrains Mono',monospace;letter-spacing:.12em;color:#6b7280}}
.mark{{position:absolute;left:872px;top:676px;font:600 11px 'JetBrains Mono',monospace;
 letter-spacing:.2em;color:#4b5060}}
</style></head><body>
<div class="card"><div class="bar"><i class="dot"></i><i class="dot"></i><i class="dot"></i>
<span>niki — ~/app</span></div><pre>{terminal}</pre></div>
<div class="copy"><div class="eyebrow">{slide['eyebrow']}</div><h1>{slide['title']}</h1>
<p>{slide['body']}</p><div class="rule"></div>
<div class="foot">NIKI AGENT {VERSION} · ONE NATIVE BINARY</div></div>
<div class="mark">NIKI</div>
</body></html>"""


LOOP = [
    ("02-typed", "You ask for a change"),
    ("03-shell-card", "It asks before it runs a command"),
    ("04-done", "It reports what it did and checked"),
    ("06-changes", "You see every hunk it wrote"),
    ("07-pinned", "You pin the one to fix"),
    ("08-steer-draft", "You tell it what to change"),
]


def loop_page(index):
    frame, _ = LOOP[index]
    steps = "".join(
        f'<li class="{"on" if i == index else ""}">{html.escape(label)}</li>'
        for i, (_, label) in enumerate(LOOP)
    )
    slide = {
        "frame": frame,
        "eyebrow": "NIKI AGENT",
        "title": "Watch it work. Steer every change.",
        "body": f'<ol class="steps">{steps}</ol>',
    }
    text = page(slide).replace(
        "</style>",
        ".steps{{margin:4px 0 0;padding-left:20px;font:15px/2 Ubuntu,sans-serif;color:#6b7280}}"
        ".steps li.on{{color:#f3f4f7;font-weight:700}}".replace("{{", "{").replace("}}", "}")
        + "</style>",
        1,
    )
    return text.replace("<p><ol", "<div><ol").replace("</ol></p>", "</ol></div>")


def loop():
    OUT.mkdir(exist_ok=True)
    pngs = []
    for index in range(len(LOOP)):
        html_path = OUT / f"loop-{index}.html"
        html_path.write_text(loop_page(index))
        png = OUT / f"loop-{index}.png"
        shoot(html_path, png)
        pngs.append(png)
    listing = OUT / "loop.txt"
    lines = []
    for png in pngs:
        lines += [f"file '{png}'", "duration 2.2"]
    lines.append(f"file '{pngs[-1]}'")
    listing.write_text("\n".join(lines) + "\n")
    ffmpeg = shutil.which("ffmpeg") or str(Path.home() / "bin/ffmpeg")
    gif = OUT / "00-loop.gif"
    subprocess.run(
        [
            ffmpeg, "-y", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i", str(listing),
            "-vf", "fps=10,split[a][b];[a]palettegen=max_colors=96[p];[b][p]paletteuse=dither=none",
            "-loop", "0", str(gif),
        ],
        check=True,
    )
    print("wrote", gif, gif.stat().st_size, "bytes")


def shoot(html_path, png_path):
    subprocess.run(
        [
            str(chrome()), "--headless=new", "--no-sandbox", "--disable-gpu",
            "--hide-scrollbars", "--force-device-scale-factor=1",
            "--window-size=1270,760", f"--screenshot={png_path}", f"file://{html_path}",
        ],
        check=True, capture_output=True, timeout=120,
    )


def main(names):
    OUT.mkdir(exist_ok=True)
    for slide in SLIDES:
        if names and slide["file"] not in names:
            continue
        html_path = OUT / f"{slide['file']}.html"
        html_path.write_text(page(slide))
        png = OUT / f"{slide['file']}.png"
        shoot(html_path, png)
        print("wrote", png)


if __name__ == "__main__":
    if sys.argv[1:] == ["loop"]:
        loop()
    else:
        main(sys.argv[1:])
