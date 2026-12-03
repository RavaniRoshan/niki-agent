#!/usr/bin/env python3
"""Drive the shipped binary through the gallery story and capture frames.

A loopback OpenAI-compatible server answers like a model would, chosen by
where each conversation stands, so concurrent takes get their own answers.
Niki runs in a tmux pane; each beat is captured with `tmux capture-pane -e`
into frames/<name>.ans (SGR) and .txt (plain).
"""

import http.server
import json
import os
import shlex
import shutil
import socketserver
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
NIKI = Path(os.environ.get("NIKI_BIN", REPO / "rust/target/release/niki"))
COLS, ROWS = int(os.environ.get("COLS", "100")), int(os.environ.get("ROWS", "34"))
STAGE = Path("/tmp")
WORK = Path(os.environ.get("GALLERY_WORK", "/tmp/niki-gallery"))
FRAMES = WORK / "frames"
SOCKET = WORK / "tmux.sock"

NAV = """function linkClass(item, active) {
  return 'nav-link';
}

module.exports = { linkClass };
"""
STYLES = """.nav-link {
  color: inherit;
  padding: 0 0.5rem;
}
"""
TEST = """const test = require('node:test');
const assert = require('node:assert');
const { linkClass } = require('../src/nav.js');

test('the active link is underlined', () => {
  assert.strictEqual(linkClass({ href: '/docs' }, '/docs'), 'nav-link underline');
});

test('other links stay plain', () => {
  assert.strictEqual(linkClass({ href: '/blog' }, '/docs'), 'nav-link');
});
"""
PROMPT = "Underline the active nav link, then run the tests"
TAKES = "Add a dark mode toggle to the nav"


def call(call_id, name, arguments):
    return {"tool": (call_id, name, json.dumps(arguments))}


MAIN = [
    call("call_1", "read_file", {"file_path": "src/nav.js"}),
    call(
        "call_2",
        "edit_file",
        {
            "file_path": "src/nav.js",
            "old_string": "  return 'nav-link';",
            "new_string": "  return item.href === active ? 'nav-link underline' : 'nav-link';",
        },
    ),
    call(
        "call_3",
        "edit_file",
        {
            "file_path": "src/styles.css",
            "old_string": "  padding: 0 0.5rem;\n}",
            "new_string": "  padding: 0 0.5rem;\n}\n\n.underline {\n  text-decoration: underline;\n  text-underline-offset: 0.2em;\n}",
        },
    ),
    call("call_4", "shell", {"command": "node --test"}),
    {
        "text": "Done. `linkClass` in src/nav.js now adds `underline` for the active link, "
        "and src/styles.css defines it. `node --test` passes: 2 of 2."
    },
]

TAKE_VARIANTS = {
    "A": [
        call(
            "takeA_1",
            "write_file",
            {
                "file_path": "src/theme.js",
                "content": "function toggleTheme(root) {\n  root.classList.toggle('dark');\n}\n\nmodule.exports = { toggleTheme };\n",
            },
        ),
        {"text": "Added toggleTheme in src/theme.js; it flips a `dark` class on the root."},
    ],
    "B": [
        call(
            "takeB_1",
            "write_file",
            {
                "file_path": "src/theme.js",
                "content": "const KEY = 'theme';\n\nfunction toggleTheme(root, storage) {\n  const next = root.dataset.theme === 'dark' ? 'light' : 'dark';\n  root.dataset.theme = next;\n  storage.setItem(KEY, next);\n  return next;\n}\n\nmodule.exports = { toggleTheme };\n",
            },
        ),
        call(
            "takeB_2",
            "edit_file",
            {
                "file_path": "src/styles.css",
                "old_string": ".nav-link {",
                "new_string": "[data-theme='dark'] {\n  color-scheme: dark;\n}\n\n.nav-link {",
            },
        ),
        {"text": "Added a toggle that remembers the choice, and dark colours keyed on `data-theme`."},
    ],
}
take_lock = threading.Lock()
take_order = []


def sse(chunks):
    return "".join(f"data: {json.dumps(chunk)}\n\n" for chunk in chunks) + "data: [DONE]\n\n"


def reply(step, prompt_tokens):
    if "text" in step:
        words = step["text"].split(" ")
        chunks = [
            {"choices": [{"delta": {"content": word + (" " if i < len(words) - 1 else "")}, "finish_reason": None}]}
            for i, word in enumerate(words)
        ]
        chunks.append({"choices": [{"delta": {}, "finish_reason": "stop"}]})
    else:
        call_id, name, arguments = step["tool"]
        chunks = [
            {"choices": [{"delta": {"tool_calls": [{"index": 0, "id": call_id, "type": "function", "function": {"name": name, "arguments": arguments}}]}, "finish_reason": None}]},
            {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
        ]
    chunks.append({"choices": [], "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 40}})
    return sse(chunks)


def plan_for(body):
    messages = body.get("messages", [])
    last_user = max(i for i, m in enumerate(messages) if m.get("role") == "user")
    prompt = messages[last_user].get("content") or ""
    if isinstance(prompt, list):
        prompt = " ".join(part.get("text", "") for part in prompt)
    step = sum(1 for m in messages[last_user:] if m.get("role") == "assistant")
    if TAKES.split()[2] in prompt:
        ids = [c["id"] for m in messages for c in (m.get("tool_calls") or [])]
        if ids:
            variant = ids[0][4]
        else:
            with take_lock:
                variant = "A" if "A" not in take_order else "B"
                take_order.append(variant)
        steps = TAKE_VARIANTS[variant]
    else:
        steps = MAIN
    return steps[min(step, len(steps) - 1)]


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        raw = self.rfile.read(length)
        body = json.loads(raw)
        step = plan_for(body)
        time.sleep(0.6)
        payload = reply(step, max(1, len(raw) // 4)).encode()
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


def tmux(*args, check=True):
    return subprocess.run(["tmux", "-S", str(SOCKET), *args], check=check, capture_output=True, text=True)


def screen():
    return tmux("capture-pane", "-p", "-t", "demo").stdout


def wait_for(text, timeout=30):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if text in screen():
            time.sleep(0.4)
            return
        time.sleep(0.2)
    shot("timeout")
    raise SystemExit(f"timed out waiting for {text!r}; see {FRAMES / 'timeout.txt'}")


def shot(name):
    (FRAMES / f"{name}.ans").write_text(tmux("capture-pane", "-e", "-p", "-t", "demo").stdout)
    (FRAMES / f"{name}.txt").write_text(screen())
    print("captured", name, flush=True)


def keys(*sequence):
    for key in sequence:
        tmux("send-keys", "-t", "demo", key)
        time.sleep(0.15)


def typed(text):
    tmux("send-keys", "-t", "demo", "-l", text)
    time.sleep(0.3)


def git(*args):
    subprocess.run(["git", "-C", str(STAGE / "app"), "-c", "user.email=demo@niki", "-c", "user.name=demo", *args], check=True, capture_output=True)


def main(beats):
    shutil.rmtree(STAGE / "app", ignore_errors=True)
    shutil.rmtree(STAGE / "niki-home", ignore_errors=True)
    shutil.rmtree(FRAMES, ignore_errors=True)
    FRAMES.mkdir(parents=True)
    app = STAGE / "app"
    (app / "src").mkdir(parents=True)
    (app / "test").mkdir()
    (app / "src/nav.js").write_text(NAV)
    (app / "src/styles.css").write_text(STYLES)
    (app / "test/nav.test.js").write_text(TEST)
    (app / ".gitignore").write_text("node_modules/\n")
    git("init", "-q", "-b", "main")
    git("add", "-A")
    git("commit", "-qm", "nav")

    server = Server(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    niki_home = STAGE / "niki-home"
    niki_home.mkdir()
    config = niki_home / "config.toml"
    config.write_text(
        f'[models]\ndefault = "demo:scripted"\n\n[providers.demo]\nbase_url = "http://127.0.0.1:{server.server_address[1]}/v1"\nprotocol = "openai"\nkeyless = true\n'
    )

    node = Path(shutil.which("node")).parent
    subprocess.run(
        [str(NIKI), "trust", "--root", str(app)],
        env={"HOME": str(STAGE), "NIKI_HOME": str(niki_home), "PATH": "/usr/bin:/bin"},
        check=True,
        capture_output=True,
    )
    env = " ".join(
        shlex.quote(pair)
        for pair in [
            f"HOME={STAGE}",
            f"NIKI_HOME={niki_home}",
            "TERM=tmux-256color",
            "COLORTERM=truecolor",
            f"PATH={node}:/usr/bin:/bin",
        ]
    )
    command = f"cd {shlex.quote(str(app))} && env -i {env} {NIKI} --config {config} --mode auto"
    tmux("kill-server", check=False)
    tmux(
        "-f", "/dev/null", "new-session", "-d", "-s", "demo", "-x", str(COLS), "-y", str(ROWS),
        "env -i PATH=/usr/bin:/bin TERM=tmux-256color bash --norc --noprofile",
    )
    tmux("set-option", "-t", "demo", "status", "off", check=False)
    time.sleep(0.5)
    tmux("send-keys", "-t", "demo", "-l", "clear; " + command)
    tmux("send-keys", "-t", "demo", "Enter")
    try:
        beats(app)
    finally:
        tmux("kill-server", check=False)
        server.shutdown()


def story(app):
    wait_for("Ask Niki")
    shot("01-welcome")
    typed(PROMPT)
    shot("02-typed")
    keys("Enter")
    wait_for("node --test", timeout=40)
    wait_for("Allow", timeout=20)
    shot("03-shell-card")
    keys("y")
    wait_for("2 of 2", timeout=60)
    time.sleep(1.5)
    shot("04-done")
    keys("M-w")
    time.sleep(1.0)
    shot("05-workspace")
    keys("M-c")
    time.sleep(2.0)
    shot("06-changes")
    keys("M-p")
    time.sleep(0.5)
    shot("07-pinned")
    keys("M-a")
    time.sleep(0.5)
    typed("keep plain links without the underline class")
    shot("08-steer-draft")
    keys("C-u")
    time.sleep(0.3)
    keys("Escape", "Escape")
    time.sleep(0.5)
    keys("M-w")
    time.sleep(0.8)
    # The person edits a file the turn touched; undo must leave it alone.
    styles = app / "src/styles.css"
    styles.write_text(styles.read_text() + "\n/* my own tweak */\n")
    typed("/undo")
    keys("Enter")
    time.sleep(1.0)
    shot("09-undo")
    typed("/takes " + TAKES)
    keys("Enter")
    wait_for("every take finished", timeout=90)
    time.sleep(0.5)
    shot("10-takes")
    typed("/takes diff 2")
    keys("Enter")
    time.sleep(1.0)
    shot("11-takes-diff")


if __name__ == "__main__":
    main(story)
