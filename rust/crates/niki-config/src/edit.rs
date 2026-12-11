//! Small, comment-preserving edits to `config.toml`.
//!
//! The connect screen writes two things: a default model and, for an endpoint
//! the product does not ship, a `[providers.<name>]` block. Both edits are
//! line-based so the rest of the file — comments, ordering, unrelated tables —
//! survives untouched. A full parse-and-reserialise would reorder every table
//! and drop every comment, which is not a trade a person's hand-written file
//! should have to make.

/// Replace `[models].default`, adding the table when it is absent.
#[must_use]
pub fn set_default_model(text: &str, spec: &str) -> String {
    set_in_table(text, "models", "default", &quote(spec))
}

/// Set one `[ui]` key, adding the table when it is absent.
///
/// `value` is a TOML literal: a quoted string for `theme` and `motion`, `true`
/// or `false` for the effect switches. The rest of the file keeps its comments
/// and ordering, like every other edit here.
#[must_use]
pub fn set_ui(text: &str, key: &str, value: &str) -> String {
    set_in_table(text, "ui", key, value)
}

/// Set one `[ui.workspace]` key, adding the sub-table when it is absent.
///
/// This is a separate entry point from [`set_ui`], not a dotted key under
/// `[ui]`: TOML forbids defining the same table both ways, so the workspace
/// preferences always land in their own table.
#[must_use]
pub fn set_ui_workspace(text: &str, key: &str, value: &str) -> String {
    set_in_table(text, "ui.workspace", key, value)
}

/// Set `key = value` inside `[table]`, adding the table when it is absent.
#[must_use]
fn set_in_table(text: &str, table: &str, key: &str, value: &str) -> String {
    let Some(header) = find_table(text, table) else {
        let mut output = text.to_owned();
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str(&format!("[{table}]\n"));
        output.push_str(&format!("{key} = {value}\n"));
        return output;
    };

    let end = table_end(text, header);
    let lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut out: Vec<String> = lines[..=header].to_vec();
    let mut replaced = false;
    for line in &lines[header + 1..end] {
        if !replaced && key_of(line) == Some(key) {
            out.push(replace_line(line, key, value));
            replaced = true;
        } else {
            out.push(line.clone());
        }
    }
    if !replaced {
        out.insert(header + 1, format!("{key} = {value}"));
    }
    out.extend(lines[end..].iter().cloned());
    finish(out)
}

/// Add or replace one `[providers.<name>]` block at the end of the file.
///
/// The block names the endpoint, the protocol and, when it is not keyless, the
/// environment variable the key would be read from. The key itself belongs in
/// `credentials.toml`, which [`super::credentials`] writes.
#[must_use]
pub fn set_provider(
    text: &str,
    name: &str,
    base_url: &str,
    protocol: &str,
    keyless: bool,
) -> String {
    let header = format!("providers.{name}");
    let mut block = vec![
        format!("[providers.{name}]"),
        format!("base_url = {}", quote(base_url)),
        format!("protocol = {}", quote(protocol)),
    ];
    if keyless {
        block.push("keyless = true".to_owned());
    } else {
        block.push(format!("api_key_env = {}", quote(&env_name(name))));
    }

    let body = match find_table(text, &header) {
        Some(start) => {
            let end = table_end(text, start);
            let lines: Vec<&str> = text.lines().collect();
            let mut out: Vec<String> = lines[..start]
                .iter()
                .map(|line| (*line).to_owned())
                .collect();
            out.extend(block);
            out.extend(lines[end..].iter().map(|line| (*line).to_owned()));
            out
        }
        None => {
            let mut out: Vec<String> = text.lines().map(str::to_owned).collect();
            if out.last().is_some_and(|line| !line.trim().is_empty()) {
                out.push(String::new());
            }
            out.extend(block);
            out
        }
    };
    finish(body)
}

/// One MCP server entry as `niki mcp add` writes it.
///
/// Values are written exactly as given, so a `${VAR}` reference stays a
/// reference in the file and is expanded when the configuration is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEntry {
    /// How the server is reached.
    pub transport: McpEntryTransport,
    /// Seconds allowed for the handshake and every request.
    pub timeout: Option<u64>,
}

/// The transport an [`McpEntry`] declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpEntryTransport {
    /// A child process on stdin/stdout.
    Stdio {
        /// Executable to run.
        command: String,
        /// Arguments passed to it.
        args: Vec<String>,
        /// Extra environment variables.
        env: std::collections::BTreeMap<String, String>,
        /// Working directory.
        cwd: Option<String>,
    },
    /// A streamable HTTP endpoint.
    Http {
        /// Endpoint URL.
        url: String,
        /// Headers sent with every request.
        headers: std::collections::BTreeMap<String, String>,
    },
}

/// Whether `name` can be written as a bare `[mcp_servers.<name>]` key.
///
/// Letters, digits, `-` and `_` only: the name also becomes part of every tool
/// name (`mcp__<name>__<tool>`), where anything else would be a surprise.
#[must_use]
pub fn is_mcp_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

/// Add or replace `[mcp_servers.<name>]`, dropping any sub-table of the old
/// entry. The rest of the file keeps its comments and order.
#[must_use]
pub fn set_mcp_server(text: &str, name: &str, entry: &McpEntry) -> String {
    let mut block = vec![format!("[mcp_servers.{name}]")];
    match &entry.transport {
        McpEntryTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            block.push("type = \"stdio\"".to_owned());
            block.push(format!("command = {}", quote(command)));
            if !args.is_empty() {
                let args: Vec<String> = args.iter().map(|arg| quote(arg)).collect();
                block.push(format!("args = [{}]", args.join(", ")));
            }
            if !env.is_empty() {
                block.push(format!("env = {}", inline_table(env)));
            }
            if let Some(cwd) = cwd {
                block.push(format!("cwd = {}", quote(cwd)));
            }
        }
        McpEntryTransport::Http { url, headers } => {
            block.push("type = \"http\"".to_owned());
            block.push(format!("url = {}", quote(url)));
            if !headers.is_empty() {
                block.push(format!("headers = {}", inline_table(headers)));
            }
        }
    }
    if let Some(timeout) = entry.timeout {
        block.push(format!("timeout = {timeout}"));
    }

    let (without, _) = remove_mcp_server(text, name);
    let mut out: Vec<String> = without.lines().map(str::to_owned).collect();
    if out.last().is_some_and(|line| !line.trim().is_empty()) {
        out.push(String::new());
    }
    out.extend(block);
    finish(out)
}

/// Remove `[mcp_servers.<name>]` and every `[mcp_servers.<name>.…]` sub-table.
///
/// Returns the new text and whether anything was removed. Comment lines right
/// above a removed header stay, because they may describe what follows.
#[must_use]
pub fn remove_mcp_server(text: &str, name: &str) -> (String, bool) {
    let header = format!("[mcp_servers.{name}]");
    let nested = format!("[mcp_servers.{name}.");
    let mut out = Vec::new();
    let mut skipping = false;
    let mut removed = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let is_header = trimmed.starts_with('[') && trimmed.ends_with(']');
        if is_header {
            skipping = trimmed == header || trimmed.starts_with(&nested);
            removed |= skipping;
        }
        if !skipping {
            out.push(line.to_owned());
        }
    }
    if !removed {
        return (text.to_owned(), false);
    }
    while out
        .last()
        .is_some_and(|line: &String| line.trim().is_empty())
    {
        out.pop();
    }
    if out.is_empty() {
        return (String::new(), true);
    }
    (finish(out), true)
}

/// Whether `text` is valid TOML, with the parser's message when it is not.
///
/// An edit is checked with this before it is written, so a line-based change
/// that collided with a hand-written table never reaches the file.
///
/// # Errors
///
/// Returns the parser's message.
pub fn check_toml(text: &str) -> Result<(), String> {
    toml::from_str::<toml::Table>(text)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// A TOML inline table of string values with quoted keys.
fn inline_table(map: &std::collections::BTreeMap<String, String>) -> String {
    let pairs: Vec<String> = map
        .iter()
        .map(|(key, value)| format!("{} = {}", quote(key), quote(value)))
        .collect();
    format!("{{ {} }}", pairs.join(", "))
}

/// The environment variable a custom provider's key would come from.
#[must_use]
pub fn env_name(provider: &str) -> String {
    let mut name = String::new();
    for character in provider.chars() {
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_uppercase());
        } else {
            name.push('_');
        }
    }
    format!("{name}_API_KEY")
}

/// The 0-based line index of a table header, matching `[name]` exactly.
fn find_table(text: &str, name: &str) -> Option<usize> {
    let wanted = format!("[{name}]");
    text.lines().position(|line| line.trim() == wanted.as_str())
}

/// The first line index at or after `header` that starts a new table.
fn table_end(text: &str, header: usize) -> usize {
    let mut index = header + 1;
    for line in text.lines().skip(header + 1) {
        if line.trim_start().starts_with('[') && line.trim_end().ends_with(']') {
            return index;
        }
        index += 1;
    }
    index
}

/// The key on a `key = value` line, when the line has one.
fn key_of(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let (key, _) = trimmed.split_once('=')?;
    Some(key.trim())
}

/// Replace a `key = value` line, keeping a trailing `# comment`.
///
/// The value is replaced in place, so the line keeps the comment a person put
/// beside it rather than losing it to the edit.
fn replace_line(line: &str, key: &str, value: &str) -> String {
    match inline_comment(line) {
        Some(comment) => format!("{key} = {value} {comment}"),
        None => format!("{key} = {value}"),
    }
}

/// The trailing `# …` on a line, when the `#` is outside a quoted string.
fn inline_comment(line: &str) -> Option<&str> {
    let mut quoted = false;
    let mut escaped = false;
    for (index, character) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '#' if !quoted => return Some(line[index..].trim_end()),
            _ => {}
        }
    }
    None
}

/// A TOML basic string.
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Join lines with one trailing newline.
fn finish(lines: Vec<String>) -> String {
    let mut text = lines.join("\n");
    while text.ends_with("\n\n") {
        text.pop();
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_models_table_is_appended() {
        let text = "[providers.groq]\nbase_url = \"https://api.groq.com/openai/v1\"\n";
        let out = set_default_model(text, "groq:llama-3.3-70b");
        assert!(out.contains("[models]\ndefault = \"groq:llama-3.3-70b\""));
        assert!(
            out.contains("[providers.groq]"),
            "the provider block survives"
        );
    }

    #[test]
    fn an_existing_default_is_replaced_in_place() {
        let text = "[models]\n# keep me\ndefault = \"old:model\"\ntemperature = 0.2\n";
        let out = set_default_model(text, "new:model");
        assert_eq!(
            out,
            "[models]\n# keep me\ndefault = \"new:model\"\ntemperature = 0.2\n"
        );
    }

    #[test]
    fn a_models_table_without_a_default_gets_one_after_the_header() {
        let text = "[models]\ntemperature = 0.2\n";
        let out = set_default_model(text, "a:b");
        assert_eq!(out, "[models]\ndefault = \"a:b\"\ntemperature = 0.2\n");
    }

    #[test]
    fn a_key_in_another_table_is_not_mistaken_for_the_default() {
        let text = "[ui]\ndefault = \"dark\"\n\n[models]\n";
        let out = set_default_model(text, "a:b");
        assert!(out.contains("[ui]\ndefault = \"dark\""));
        assert!(out.contains("[models]\ndefault = \"a:b\""));
    }

    #[test]
    fn a_custom_provider_is_appended_and_then_replaced() {
        let text = "[models]\ndefault = \"a:b\"\n";
        let once = set_provider(text, "custom", "https://example.test/v1", "openai", false);
        assert!(once.contains("[providers.custom]"));
        assert!(once.contains("api_key_env = \"CUSTOM_API_KEY\""));
        let twice = set_provider(&once, "custom", "https://other.test/v1", "openai", false);
        assert_eq!(
            twice.matches("[providers.custom]").count(),
            1,
            "a second write replaces rather than duplicates"
        );
        assert!(twice.contains("https://other.test/v1"));
    }

    #[test]
    fn a_keyless_provider_writes_the_flag() {
        let out = set_provider("", "local", "http://localhost:8080/v1", "openai", true);
        assert!(out.contains("keyless = true"));
        assert!(!out.contains("api_key_env"));
    }

    fn http_entry(url: &str) -> McpEntry {
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("Authorization".to_owned(), "Bearer ${TOKEN}".to_owned());
        McpEntry {
            transport: McpEntryTransport::Http {
                url: url.to_owned(),
                headers,
            },
            timeout: Some(30),
        }
    }

    #[test]
    fn an_http_server_is_appended_and_reads_back() {
        let text = "# my config\n[models]\ndefault = \"a:b\"\n";
        let out = set_mcp_server(text, "docs", &http_entry("https://mcp.example.test/mcp"));
        assert!(out.starts_with("# my config\n[models]"), "{out}");
        assert!(
            out.contains("[mcp_servers.docs]\ntype = \"http\"\n"),
            "{out}"
        );
        assert!(
            out.contains("headers = { \"Authorization\" = \"Bearer ${TOKEN}\" }"),
            "{out}"
        );
        check_toml(&out).expect("valid TOML");
        let parsed: toml::Table = toml::from_str(&out).expect("parse");
        let docs = &parsed["mcp_servers"]["docs"];
        assert_eq!(docs["url"].as_str(), Some("https://mcp.example.test/mcp"));
        assert_eq!(docs["timeout"].as_integer(), Some(30));
    }

    #[test]
    fn a_stdio_server_writes_its_command_arguments_and_environment() {
        let mut env = std::collections::BTreeMap::new();
        env.insert("ROOT".to_owned(), "/srv/a b".to_owned());
        let entry = McpEntry {
            transport: McpEntryTransport::Stdio {
                command: "npx".to_owned(),
                args: vec!["-y".to_owned(), "server \"quoted\"".to_owned()],
                env,
                cwd: Some("/tmp".to_owned()),
            },
            timeout: None,
        };
        let out = set_mcp_server("", "files", &entry);
        let parsed: toml::Table = toml::from_str(&out).expect("parse");
        let files = &parsed["mcp_servers"]["files"];
        assert_eq!(files["command"].as_str(), Some("npx"));
        assert_eq!(files["args"][1].as_str(), Some("server \"quoted\""));
        assert_eq!(files["env"]["ROOT"].as_str(), Some("/srv/a b"));
        assert_eq!(files["cwd"].as_str(), Some("/tmp"));
        assert!(files.get("timeout").is_none());
    }

    #[test]
    fn replacing_a_server_drops_its_old_sub_tables() {
        let text = "[mcp_servers.docs]\nurl = \"https://old.test\"\n\n\
                    [mcp_servers.docs.headers]\nX = \"1\"\n\n[ui]\ntheme = \"mono\"\n";
        let out = set_mcp_server(text, "docs", &http_entry("https://new.test"));
        assert_eq!(out.matches("[mcp_servers.docs]").count(), 1);
        assert!(!out.contains("[mcp_servers.docs.headers]"), "{out}");
        assert!(!out.contains("old.test"));
        assert!(out.contains("[ui]\ntheme = \"mono\""), "{out}");
        check_toml(&out).expect("valid TOML");
    }

    #[test]
    fn removing_a_server_keeps_its_neighbours() {
        let text = "[mcp_servers.a]\ncommand = \"x\"\n\n[mcp_servers.b]\ncommand = \"y\"\n\n\
                    [mcp_servers.b.env]\nK = \"v\"\n\n[mcp_servers.bb]\ncommand = \"z\"\n";
        let (out, removed) = remove_mcp_server(text, "b");
        assert!(removed);
        assert!(out.contains("[mcp_servers.a]"));
        assert!(
            out.contains("[mcp_servers.bb]"),
            "a name with the same prefix stays"
        );
        assert!(!out.contains("[mcp_servers.b]"));
        assert!(!out.contains("[mcp_servers.b.env]"));
        let (same, removed) = remove_mcp_server(&out, "missing");
        assert!(!removed);
        assert_eq!(same, out);
    }

    #[test]
    fn server_names_are_plain_words() {
        assert!(is_mcp_name("docs-2_x"));
        assert!(!is_mcp_name(""));
        assert!(!is_mcp_name("a.b"));
        assert!(!is_mcp_name("a b"));
    }

    #[test]
    fn the_environment_name_is_upper_snake_case() {
        assert_eq!(env_name("my-endpoint"), "MY_ENDPOINT_API_KEY");
        assert_eq!(env_name("groq"), "GROQ_API_KEY");
    }
}
