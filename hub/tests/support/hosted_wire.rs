//! Normalize provider envelopes into the tool-surface contract's typed representation.
use std::collections::BTreeSet;

use serde_json::Value;

use super::{Purpose, Surface};

fn canonical(name: &str) -> &str {
    name.strip_prefix("functions.")
        .or_else(|| name.strip_prefix("functions__"))
        .unwrap_or(name)
}

fn tools(value: &Value, namespace: &str, out: &mut Surface) {
    for tool in value.as_array().into_iter().flatten() {
        let name = tool["function"]["name"]
            .as_str()
            .or_else(|| tool["name"].as_str())
            .expect("tool schema has a wire name");
        let alias = if namespace.is_empty() {
            name.to_owned()
        } else {
            format!("{namespace}.{name}")
        };
        if let Some(children) = tool.get("tools") {
            tools(children, &alias, out);
        } else {
            let name = canonical(&alias).to_owned();
            out.tools.insert(name.clone());
            out.aliases.insert((name, alias));
            for description in [tool.get("description"), tool["function"].get("description")]
                .into_iter()
                .flatten()
            {
                text(description, &mut |text| {
                    references(text, &mut out.references);
                });
            }
        }
    }
}

fn text(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(value) => visit(value),
        Value::Array(parts) => {
            for part in parts {
                if let Some(value) = part.get("text") {
                    text(value, visit);
                }
            }
        }
        Value::Null => {}
        Value::Bool(_) | Value::Number(_) | Value::Object(_) => {
            panic!("unrecognized prompt content: {value}")
        }
    }
}

fn references(text: &str, out: &mut BTreeSet<String>) {
    for line in text.lines() {
        // Stock's history URI docs cross-reference archive.transcript's query format.
        // This exact pair is not an eval advertisement; other helpers remain forbidden.
        let declaration = line
            .trim()
            .strip_prefix("- ")
            .unwrap_or(line.trim())
            .trim_start_matches('`');
        let history = declaration.starts_with("history://");
        for token in line.split(|c: char| !(c.is_ascii_alphanumeric() || "_./:-".contains(c))) {
            let token = token.trim_end_matches('.');
            let helper = token.split_once('.').is_some_and(|(namespace, _)| {
                matches!(
                    namespace,
                    "commit"
                        | "browser"
                        | "computer"
                        | "dsm"
                        | "archive"
                        | "tool"
                        | "judge"
                        | "completion"
                )
            });
            let callable = !(history && token == "archive.transcript")
                || line.match_indices(token).any(|(at, _)| {
                    line.get(at + token.len()..)
                        .is_some_and(|tail| tail.trim_start().starts_with('('))
                });
            if token.starts_with("help://eval/") || (helper && callable) {
                out.insert(token.to_owned());
            }
        }
    }
}

fn commands(text: &str, out: &mut BTreeSet<String>) {
    let mut catalog_depth = None;
    for line in text.lines() {
        if line.starts_with('#') {
            let depth = line.bytes().take_while(|byte| *byte == b'#').count();
            if matches!(
                line.trim_start_matches('#').trim(),
                "Tool Commands" | "MCP Tool Commands"
            ) {
                catalog_depth = Some(depth);
            } else if catalog_depth.is_some_and(|start| depth <= start) {
                catalog_depth = None;
            }
        }
        if catalog_depth.is_some()
            && let Some(name) = line
                .trim()
                .strip_prefix("- ")
                .and_then(|s| {
                    s.strip_prefix('`')
                        .or_else(|| s.split_once("→ `").map(|(_, rest)| rest))
                })
                .and_then(|s| s.split_once('`'))
                .map(|(name, _)| name)
        {
            out.insert(canonical(name).to_owned());
        }
    }
}

/// OMP 19.4+ announces commands mounted or unmounted mid-session (a delayed MCP server) in a
/// hidden `<system-notice>` message instead of rewriting the system prompt; replay each notice in
/// order over the prompt's catalog.
fn mount_notices(text: &str, out: &mut Surface) {
    for block in text.split("<system-notice>").skip(1) {
        let block = block
            .split_once("</system-notice>")
            .map_or(block, |(b, _)| b);
        let mut lines = block.trim_start().lines();
        if lines.next() != Some("Tool command inventory changed.") {
            continue;
        }
        references(block, &mut out.references);
        let mut add = None;
        for line in lines {
            if line.starts_with("Available tools.") {
                add = Some(true);
            } else if line.starts_with("Unavailable;") {
                add = Some(false);
            } else if line.starts_with("Inline command help:") {
                break;
            } else if let Some(add) = add
                && let Some((name, _)) = line
                    .strip_prefix("- `")
                    .and_then(|rest| rest.split_once('`'))
            {
                let name = canonical(name).to_owned();
                if add {
                    out.commands.insert(name);
                } else {
                    out.commands.remove(&name);
                }
            }
        }
    }
}

impl Surface {
    pub(crate) fn parse(body: &Value) -> Self {
        // OpenAI chat, Responses and Anthropic envelopes share schema names but differ in content.
        let body = body.get("request").unwrap_or(body);
        let mut out = Self {
            purpose: Purpose::ToolFree,
            agent: body["user"]
                .as_str()
                .map(|s| serde_json::from_str(s).expect("observer agent identity")),
            tools: BTreeSet::new(),
            aliases: BTreeSet::new(),
            commands: BTreeSet::new(),
            references: BTreeSet::new(),
        };
        tools(&body["tools"], "", &mut out);
        let instruction = |value: &Value, out: &mut Self| {
            text(value, &mut |text| {
                commands(text, &mut out.commands);
                references(text, &mut out.references);
            });
        };
        for key in ["system", "instructions"] {
            if let Some(value) = body.get(key) {
                instruction(value, &mut out);
            }
        }
        for message in body["messages"].as_array().into_iter().flatten() {
            match message["role"].as_str() {
                Some("system" | "developer") => instruction(&message["content"], &mut out),
                Some("user") => text(&message["content"], &mut |text| {
                    mount_notices(text, &mut out);
                }),
                _ => {}
            }
        }
        out.purpose = if out.tools.is_empty() {
            Purpose::ToolFree
        } else if out.tools.len() == 1 && out.tools.contains("submit_judgment") {
            Purpose::Judgment
        } else {
            Purpose::Coding
        };
        out
    }
}
