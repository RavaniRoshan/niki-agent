//! `niki mcp`: list, add and remove MCP servers in `config.toml` without
//! editing it by hand.
//!
//! The edit is line-based ([`niki_config::edit::set_mcp_server`]), so comments
//! and unrelated tables survive. Before anything is written the new text is
//! parsed again; a result that is not valid TOML leaves the file as it was.
//! The write is atomic and refuses to replace a file that changed while the
//! command ran.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};
use niki_config::edit::{self, McpEntry, McpEntryTransport};
use niki_config::write::{self, Update};
use serde_json::json;

/// The text `niki mcp --help` prints.
pub const USAGE: &str = "\
niki mcp — manage the MCP servers in config.toml

USAGE:
    niki mcp list [--json]
    niki mcp add <NAME> --url <URL> [--header 'Name: value']... [--timeout <S>] [--force]
    niki mcp add <NAME> [--env KEY=VALUE]... [--cwd <DIR>] [--timeout <S>] [--force]
                 -- <COMMAND> [ARGS]...
    niki mcp remove <NAME>

OPTIONS:
    --url <URL>           Reach the server over streamable HTTP
    --header 'N: V'       Send this header with every request; repeat for more.
                          Write a secret as ${VAR} so the file holds a reference
    --env KEY=VALUE       Set a variable for a stdio server; repeat for more
    --cwd <DIR>           Working directory for a stdio server
    --timeout <S>         Seconds for the handshake and every request
    --force               Replace a server that already has this name
    --json                list: print an array
    --config <PATH>       The config file (default: $NIKI_HOME/config.toml)

A name is letters, digits, '-' and '_'. Tools from the server are called
mcp__<NAME>__<tool>. Changes apply to the next session.
";

/// Run `niki mcp <args>` against the file at `config_path`.
///
/// Returns the process exit code: 0 on success, 1 when the file cannot be
/// read or written, 2 for a usage error.
pub fn run(args: &[String], config_path: &Path) -> Result<i32> {
    let Some(verb) = args.first().map(String::as_str) else {
        print!("{USAGE}");
        return Ok(2);
    };
    let rest = &args[1..];
    match verb {
        "list" | "ls" => list(rest, config_path),
        "add" => add(rest, config_path),
        "remove" | "rm" => remove(rest, config_path),
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            Ok(0)
        }
        other => {
            eprintln!("niki: unknown mcp command {other:?}; run `niki mcp --help`");
            Ok(2)
        }
    }
}

fn list(args: &[String], config_path: &Path) -> Result<i32> {
    let mut json_out = false;
    for argument in args {
        match argument.as_str() {
            "--json" => json_out = true,
            other => {
                eprintln!("niki: mcp list takes only --json, got {other:?}");
                return Ok(2);
            }
        }
    }
    let (_, text) = read(config_path)?;
    let servers = listed(&text).with_context(|| format!("read {}", config_path.display()))?;
    if json_out {
        let servers: Vec<_> = servers
            .iter()
            .map(|server| {
                json!({
                    "name": server.name,
                    "transport": server.transport,
                    "target": server.target,
                    "timeout": server.timeout,
                })
            })
            .collect();
        println!("{}", serde_json::Value::Array(servers));
        return Ok(0);
    }
    if servers.is_empty() {
        println!(
            "no MCP servers in {}; add one with `niki mcp add`",
            config_path.display()
        );
        return Ok(0);
    }
    let width = servers
        .iter()
        .map(|server| server.name.chars().count())
        .max()
        .unwrap_or(0);
    let mut out = String::new();
    for server in &servers {
        let _ = writeln!(
            out,
            "{:<width$}  {:<5}  {}",
            server.name, server.transport, server.target
        );
    }
    print!("{out}");
    Ok(0)
}

/// One configured server as `list` shows it.
struct Listed {
    name: String,
    transport: &'static str,
    target: String,
    timeout: Option<i64>,
}

/// The servers `text` declares, read as written.
///
/// `${VAR}` references are shown, not expanded, so listing never needs the
/// secrets a session would, and header and environment values are never
/// printed at all.
fn listed(text: &str) -> Result<Vec<Listed>> {
    let table: toml::Table = toml::from_str(text).context("the file is not valid TOML")?;
    let Some(servers) = table.get("mcp_servers").and_then(toml::Value::as_table) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, server) in servers {
        let text_of = |key: &str| server.get(key).and_then(toml::Value::as_str);
        let kind = text_of("type").or_else(|| text_of("transport"));
        let http = match kind {
            Some(kind) => kind.eq_ignore_ascii_case("http"),
            None => text_of("url").is_some(),
        };
        let target = if http {
            text_of("url").unwrap_or_default().to_owned()
        } else {
            let mut line = text_of("command").unwrap_or_default().to_owned();
            if let Some(args) = server.get("args").and_then(toml::Value::as_array) {
                for arg in args.iter().filter_map(toml::Value::as_str) {
                    line.push(' ');
                    line.push_str(arg);
                }
            }
            line
        };
        out.push(Listed {
            name: name.clone(),
            transport: if http { "http" } else { "stdio" },
            target,
            timeout: server.get("timeout").and_then(toml::Value::as_integer),
        });
    }
    Ok(out)
}

/// What `add` parsed from its arguments.
#[derive(Debug, Default, PartialEq, Eq)]
struct AddArgs {
    name: Option<String>,
    url: Option<String>,
    headers: BTreeMap<String, String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    timeout: Option<u64>,
    force: bool,
    command: Vec<String>,
}

fn parse_add(args: &[String]) -> Result<AddArgs> {
    let mut parsed = AddArgs::default();
    let mut iter = args.iter();
    while let Some(argument) = iter.next() {
        let mut value = |flag: &str| {
            iter.next()
                .cloned()
                .with_context(|| format!("{flag} needs a value"))
        };
        match argument.as_str() {
            "--" => {
                parsed.command = iter.by_ref().cloned().collect();
                break;
            }
            "--url" => parsed.url = Some(value("--url")?),
            "--header" | "-H" => {
                let raw = value("--header")?;
                let Some((key, header)) = raw.split_once(':') else {
                    bail!("--header takes 'Name: value', got {raw:?}");
                };
                let key = key.trim();
                if key.is_empty() {
                    bail!("--header takes 'Name: value', got {raw:?}");
                }
                parsed
                    .headers
                    .insert(key.to_owned(), header.trim().to_owned());
            }
            "--env" | "-e" => {
                let raw = value("--env")?;
                let Some((key, setting)) = raw.split_once('=') else {
                    bail!("--env takes KEY=VALUE, got {raw:?}");
                };
                if key.trim().is_empty() {
                    bail!("--env takes KEY=VALUE, got {raw:?}");
                }
                parsed.env.insert(key.trim().to_owned(), setting.to_owned());
            }
            "--cwd" => parsed.cwd = Some(value("--cwd")?),
            "--timeout" => {
                let raw = value("--timeout")?;
                let seconds: u64 = raw
                    .parse()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .with_context(|| {
                        format!("--timeout needs a positive number of seconds, got {raw:?}")
                    })?;
                parsed.timeout = Some(seconds);
            }
            "--force" | "-f" => parsed.force = true,
            other if other.starts_with('-') => bail!("unknown mcp add option {other}"),
            name if parsed.name.is_none() => parsed.name = Some(name.to_owned()),
            other => {
                bail!("unexpected argument {other:?}; put a stdio server's command after `--`")
            }
        }
    }
    Ok(parsed)
}

/// Turn parsed arguments into the entry to write, or say what is wrong.
fn entry(parsed: &AddArgs) -> Result<McpEntry> {
    let transport = match (&parsed.url, parsed.command.split_first()) {
        (Some(_), Some(_)) => {
            bail!(
                "give either --url for an HTTP server or `-- <command>` for a stdio one, not both"
            )
        }
        (None, None) => {
            bail!("give --url <URL> for an HTTP server or `-- <command> [args]` for a stdio one")
        }
        (Some(url), None) => {
            if !parsed.env.is_empty() || parsed.cwd.is_some() {
                bail!("--env and --cwd are for a stdio server; an HTTP server takes --header");
            }
            if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("${"))
            {
                bail!("--url must start with https:// or http://, got {url:?}");
            }
            McpEntryTransport::Http {
                url: url.clone(),
                headers: parsed.headers.clone(),
            }
        }
        (None, Some((command, args))) => {
            if !parsed.headers.is_empty() {
                bail!("--header is for an HTTP server; a stdio server takes --env");
            }
            McpEntryTransport::Stdio {
                command: command.clone(),
                args: args.to_vec(),
                env: parsed.env.clone(),
                cwd: parsed.cwd.clone(),
            }
        }
    };
    Ok(McpEntry {
        transport,
        timeout: parsed.timeout,
    })
}

fn add(args: &[String], config_path: &Path) -> Result<i32> {
    let parsed = match parse_add(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("niki: {error:#}");
            return Ok(2);
        }
    };
    let Some(name) = parsed.name.clone() else {
        eprintln!("niki: mcp add needs a server name; run `niki mcp --help`");
        return Ok(2);
    };
    if !edit::is_mcp_name(&name) {
        eprintln!("niki: {name:?} is not a server name; use letters, digits, '-' and '_'");
        return Ok(2);
    }
    let entry = match entry(&parsed) {
        Ok(entry) => entry,
        Err(error) => {
            eprintln!("niki: {error:#}");
            return Ok(2);
        }
    };

    let (expected, text) = read(config_path)?;
    if has_server(&text, &name) && !parsed.force {
        eprintln!(
            "niki: {name} is already configured in {}; pass --force to replace it",
            config_path.display()
        );
        return Ok(2);
    }
    let next = edit::set_mcp_server(&text, &name, &entry);
    commit(config_path, expected.as_deref(), &next)?;

    for (header, value) in &parsed.headers {
        if !value.contains("${") {
            eprintln!(
                "niki: warning: the {header} header is stored as plain text in {}; \
                 write it as ${{VAR}} to keep the secret in the environment",
                config_path.display()
            );
        }
    }
    let what = match &entry.transport {
        McpEntryTransport::Http { url, .. } => format!("http {url}"),
        McpEntryTransport::Stdio { command, .. } => format!("stdio {command}"),
    };
    println!(
        "added MCP server {name} ({what}) to {}; it starts with the next session",
        config_path.display()
    );
    Ok(0)
}

fn remove(args: &[String], config_path: &Path) -> Result<i32> {
    let [name] = args else {
        eprintln!("niki: mcp remove takes one server name");
        return Ok(2);
    };
    let (expected, text) = read(config_path)?;
    let (next, removed) = edit::remove_mcp_server(&text, name);
    if !removed {
        eprintln!(
            "niki: no MCP server named {name} in {}",
            config_path.display()
        );
        return Ok(1);
    }
    commit(config_path, expected.as_deref(), &next)?;
    println!("removed MCP server {name} from {}", config_path.display());
    Ok(0)
}

/// Whether the file declares `[mcp_servers.<name>]`, read as TOML so an entry
/// written in any shape is found.
fn has_server(text: &str, name: &str) -> bool {
    toml::from_str::<toml::Table>(text)
        .ok()
        .and_then(|table| {
            table
                .get("mcp_servers")
                .and_then(toml::Value::as_table)
                .map(|servers| servers.contains_key(name))
        })
        .unwrap_or(false)
}

/// The file's bytes (`None` when absent) and its text.
fn read(path: &Path) -> Result<(Option<Vec<u8>>, String)> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes.clone())
                .with_context(|| format!("{} is not UTF-8", path.display()))?;
            Ok((Some(bytes), text))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((None, String::new())),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// Check `next` parses, then write it over the file still holding `expected`.
fn commit(path: &Path, expected: Option<&[u8]>, next: &str) -> Result<()> {
    if let Err(message) = edit::check_toml(next) {
        bail!(
            "the edit would leave {} unreadable ({message}); nothing was written. \
             Is the server also defined in another form, such as an inline table?",
            path.display()
        );
    }
    match write::replace_text(path, expected, next)
        .with_context(|| format!("write {}", path.display()))?
    {
        Update::Written => Ok(()),
        Update::Conflict => bail!(
            "{} changed while the command ran; nothing was written",
            path.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn an_http_add_reads_its_url_headers_and_timeout() {
        let parsed = parse_add(&strings(&[
            "docs",
            "--url",
            "https://mcp.example.test/mcp",
            "--header",
            "Authorization: Bearer ${TOKEN}",
            "--timeout",
            "30",
        ]))
        .expect("parse");
        assert_eq!(parsed.name.as_deref(), Some("docs"));
        assert_eq!(
            parsed.headers.get("Authorization").map(String::as_str),
            Some("Bearer ${TOKEN}")
        );
        let entry = entry(&parsed).expect("entry");
        assert!(matches!(entry.transport, McpEntryTransport::Http { .. }));
        assert_eq!(entry.timeout, Some(30));
    }

    #[test]
    fn a_stdio_add_takes_everything_after_the_separator_as_the_command() {
        let parsed = parse_add(&strings(&[
            "files",
            "--env",
            "ROOT=/srv",
            "--",
            "npx",
            "-y",
            "server",
            "--flag",
        ]))
        .expect("parse");
        let entry = entry(&parsed).expect("entry");
        let McpEntryTransport::Stdio {
            command, args, env, ..
        } = entry.transport
        else {
            panic!("stdio");
        };
        assert_eq!(command, "npx");
        assert_eq!(args, vec!["-y", "server", "--flag"]);
        assert_eq!(env.get("ROOT").map(String::as_str), Some("/srv"));
    }

    #[test]
    fn a_mixed_or_empty_add_is_refused() {
        let both =
            parse_add(&strings(&["x", "--url", "https://a.test", "--", "cmd"])).expect("parse");
        assert!(entry(&both).is_err());
        let neither = parse_add(&strings(&["x"])).expect("parse");
        assert!(entry(&neither).is_err());
        let header_on_stdio =
            parse_add(&strings(&["x", "--header", "A: b", "--", "cmd"])).expect("parse");
        assert!(entry(&header_on_stdio).is_err());
        assert!(parse_add(&strings(&["x", "--timeout", "0"])).is_err());
        assert!(parse_add(&strings(&["x", "--header", "novalue"])).is_err());
    }

    #[test]
    fn an_existing_server_is_found_in_any_shape() {
        assert!(has_server(
            "[mcp_servers.docs]\nurl = \"https://a\"\n",
            "docs"
        ));
        assert!(has_server(
            "[mcp_servers]\ndocs = { url = \"https://a\" }\n",
            "docs"
        ));
        assert!(!has_server(
            "[mcp_servers.other]\nurl = \"https://a\"\n",
            "docs"
        ));
    }
}
