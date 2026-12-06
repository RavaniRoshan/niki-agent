# Extensions

Niki can be extended without changing the binary. There are three surfaces, and
they carry different trust.

| Surface | Where it lives | What it adds |
| --- | --- | --- |
| Skills | `.niki/skills/<name>/SKILL.md`, `~/.niki/skills/<name>/SKILL.md`, two built-ins | Named instruction packs the model reads when one applies. |
| Hooks | `.niki/hooks.json`, `~/.niki/hooks.json` | Shell commands around a prompt or a tool call that can add context or block. |
| MCP servers | `[mcp_servers.<name>]` in `config.toml` | Tools from an external process or HTTP endpoint, registered beside the built-ins. |

There is no plugin loader and no extension API beyond these three surfaces in
this build. A skill is instruction text; hooks and MCP servers are code that runs
as you.

## Skills

A skill is a directory holding a `SKILL.md`: YAML front matter with a `name` and
a `description`, then instructions for a recurring job. Discovery takes the first
match for a name in this order:

1. `<workspace>/.niki/skills/<name>/SKILL.md`
2. `<workspace>/.agents/skills/<name>/SKILL.md`
3. `~/.niki/skills/<name>/SKILL.md` (or `$NIKI_HOME/skills`)
4. `~/.agents/skills/<name>/SKILL.md`, when `NIKI_HOME` is unset
5. the built-in `commit` and `review` skills, compiled into the binary

The model sees each skill's name, description and, for a project skill, the path
to read. It reads the body only when the skill applies, so a long skill costs
nothing on a turn that does not use it. Built-in bodies are short and are
included directly. A user skill under `~/.niki/skills` is outside the workspace
root, and `read_file` refuses a path there in this build; put a skill the model
must read in `.niki/skills/`. `/skills` lists what discovery found.

[Skills](/extensions/skills) covers the format, precedence, warnings, and the
two built-ins.

## Hooks

A `hooks.json` maps an event to matcher groups and command handlers. This build
runs `UserPromptSubmit`, `PreToolUse` and `PostToolUse`; other event names are
ignored with a warning. A handler receives one JSON payload on stdin and can add
context, show a notice, or block the event.

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          { "type": "command", "command": "check-shell.sh", "timeout": 60 }
        ]
      }
    ]
  }
}
```

[Hooks](/extensions/hooks) covers locations, matchers, payloads, verdicts and
timeouts.

## MCP servers

MCP servers are configured in `config.toml`. Two transports are supported:
stdio, and streamable HTTP.

```toml
# ~/.niki/config.toml

[mcp_servers.fs]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
env = { LOG_LEVEL = "debug" }
cwd = "/tmp/work"

[mcp_servers.docs]
url = "https://example.com/mcp"
headers = { Authorization = "Bearer ${DOCS_TOKEN}" }
timeout = 30
```

`niki mcp` writes the same entries from the command line, keeping the file's
comments and order and refusing to write a result that would not parse:

```bash
niki mcp add docs --url https://example.com/mcp \
  --header 'Authorization: Bearer ${DOCS_TOKEN}' --timeout 30
niki mcp add fs --env LOG_LEVEL=debug -- npx -y @modelcontextprotocol/server-filesystem /tmp
niki mcp list            # --json prints an array; header values are never shown
niki mcp remove docs
```

Quote a `${VAR}` header so the shell leaves it alone; the file then holds the
reference, not the secret. A literal header value is written with a warning.
`add` refuses a name that already exists unless `--force` is given, and
`--config <PATH>` picks another file. A change applies to the next session.

An entry without `type` infers the transport: `url` selects HTTP, `command`
selects stdio. `type = "stdio"` and `type = "http"` (or `streamable_http`) can
state it explicitly. A legacy `type = "sse"` long-lived GET stream is rejected at
load with a message naming the server.

`${VAR}` in `command`, each `args` element, `env` values, `url` and header
values is replaced with the variable's value when the file is read. `$$` writes
one literal `$`, and a `$` before anything else stays as written. An unset or
non-UTF-8 variable, an empty `${}`, or an unterminated `${` fails the load with
a message naming the server, the field and the variable. `cwd` is not
interpolated.

`timeout` is an optional per-server budget in whole seconds. It bounds the
startup handshake and every later request, and takes precedence over
`NIKI_MCP_STARTUP_TIMEOUT_SECS`. Zero and negative values are rejected at load.
Without it the handshake uses the global startup budget and each request keeps
the one-minute default.

At startup both entry points connect every configured server, concurrently, and
register each tool the server advertises as `mcp__<server>__<tool>`. A server
that fails to start does not stop the session: it is a warning line and the
remaining servers' tools are kept. The handshake budget is 10 seconds per
server; set `NIKI_MCP_STARTUP_TIMEOUT_SECS` to change it for every server, or
give one server its own `timeout`.

A tool the server does not declare read-only is approval-gated; a read-only tool
runs without asking. A headless run reports a gated call to the model as a
refusal. `/tools` lists the registry, including `mcp__` names.

MCP servers run as you and may reach the network and filesystem. The approval
covers one call, not the server's behaviour after it. See
[Permissions](/permissions).

## Trust at a glance

| Surface | Read from a repository? | Runs code? |
| --- | --- | --- |
| Skills | `.niki/skills/` | No; it is instruction text. |
| Hooks | `.niki/hooks.json` | Yes; each handler is a shell command. |
| MCP servers | `config.toml` (user configuration) | Yes; the server process or HTTP endpoint runs as you. |

Read a hook or an MCP server configuration before you trust it. Project skills,
project hooks and project instruction files are not loaded until `niki trust`
records the workspace; user-level and built-in content is never gated.
