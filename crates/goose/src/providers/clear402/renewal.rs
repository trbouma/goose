//! Renew only an outgoing metered request. The session and recovery journal
//! keep their own histories. A handoff is tool data, never a new instruction.
use super::inspections;
use serde_json::{json, Value};

const MARKER: &str = "[Goose local handoff]";
const MAX_CHANGES: usize = 4;

pub(super) fn is_handoff(message: &Value) -> bool {
    message["role"] == "tool"
        && message["content"]
            .as_str()
            .is_some_and(|s| s.starts_with(MARKER))
}

// This is a conservative history classifier, not a command runner. Compound
// reads can show up as one shell call (e.g. sed ...; echo ---; grep ...).
fn inspection(command: &str) -> bool {
    if command.contains(['\n', '\r', '$', '>', '<', '`', '#']) {
        return false;
    }
    command.split(';').all(|part| {
        let Ok(words) = shell_words::split(part) else { return false };
        if words.iter().any(|s| s != "&&" && s != "|" && (s.contains('&') || (s.contains('|') && !s.contains("\\|")))) {
            return false;
        }
        words.split(|w| w == "&&" || w == "|").all(|cmd| {
            let Some((name, args)) = cmd.split_first() else {return false};
            match name.as_str() {
                "cd" => args.len() == 1,
                "echo" => args == ["---"],
                "cat" | "head" | "tail" | "wc" | "grep" | "ls" => !args.is_empty(),
                "sed" => matches!(args, [n, expr, ..] if n == "-n" && expr.ends_with('p')
                    && (expr.starts_with('/') || expr.trim_end_matches('p').chars().all(|c| c.is_ascii_digit() || c == ','))),
                _ => false,
            }
        })
    })
}

enum Step {
    Read,
    Change(String),
}

fn completed(pair: &[Value]) -> Option<Step> {
    let [call, result] = pair else { return None };
    let [tool] = call.get("tool_calls")?.as_array()?.as_slice() else {
        return None;
    };
    if call["role"] != "assistant"
        || result["role"] != "tool"
        || tool.get("id")?.as_str()? != result.get("tool_call_id")?.as_str()?
    {
        return None;
    }
    let output = result["content"].as_str()?;
    let args: Value = serde_json::from_str(tool["function"]["arguments"].as_str()?).ok()?;
    let name = tool["function"]["name"].as_str()?;
    if matches!(name, "shell" | "developer__shell") {
        if output.trim().is_empty()
            || output.starts_with("The tool call returned")
            || output.contains("Command exited with code")
            || output.contains("Command timed out")
            || output.contains("Output collection error")
            || !inspection(args["command"].as_str()?)
        {
            return None;
        }
        return Some(Step::Read);
    }
    if !inspections::reported_edit(pair) {
        return None;
    }
    let path = args["path"].as_str()?;
    let (verb, change) = if matches!(name, "edit" | "developer__edit") {
        ("Edited", args["after"].as_str()?)
    } else {
        (
            if output.starts_with("Created ") {
                "Created"
            } else {
                "Wrote"
            },
            args["content"].as_str()?,
        )
    };
    if !output.starts_with(&format!("{verb} {path} (")) {
        return None;
    }
    // Use a short changed line as evidence, never a full diff or shell output.
    let before = args["before"].as_str().unwrap_or_default();
    let sample = change
        .lines()
        .map(str::trim)
        .find(|line| line.len() >= 5 && !before.contains(line))
        .unwrap_or(if change.is_empty() {
            "deletion"
        } else {
            "content updated"
        });
    Some(Step::Change(format!(
        "{verb} {} ({})",
        clip(path, 72),
        clip(sample, 88)
    )))
}

fn clip(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn remaining(request: &str) -> String {
    let tasks = request
        .lines()
        .map(str::trim)
        .filter_map(|s| s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")))
        .filter(|s| !s.starts_with("[x]") && !s.starts_with("[X]"))
        .map(|s| s.strip_prefix("[ ] ").unwrap_or(s))
        .take(6)
        .map(|s| clip(s, 68))
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        clip(request, 160)
    } else {
        tasks.join(" | ")
    }
}

// Keep a real call/result pair as the carrier so tool evidence stays at
// tool priority. Never split a parallel batch or remove the newest results.
pub(super) fn renew(body: &mut Value) -> bool {
    let Some(history) = body["messages"].as_array_mut() else {
        return false;
    };
    let Some(user) = history.iter().rposition(|m| m["role"] == "user") else {
        return false;
    };
    let Some(latest) = history.iter().rposition(|m| m["role"] != "tool") else {
        return false;
    };
    if latest <= user
        || latest + 1 >= history.len()
        || history[latest]["role"] != "assistant"
        || history.iter().any(is_handoff)
    {
        return false;
    }
    let mut changes = Vec::new();
    let mut reads = 0;
    let mut indices = Vec::new();
    for i in user + 1..latest.saturating_sub(1) {
        if history[i + 2]["role"] == "tool" {
            continue;
        }
        match completed(&history[i..i + 2]) {
            Some(Step::Read) => reads += 1,
            Some(Step::Change(detail)) => changes.push(detail),
            None => continue,
        }
        indices.push(i);
    }
    let Some(&anchor) = indices
        .iter()
        .min_by_key(|&&i| history[i].to_string().len())
    else {
        return false;
    };
    let details = &changes[changes.len().saturating_sub(MAX_CHANGES)..];
    let note = format!(
        "{MARKER} Earlier exchanges condensed. {reads} inspection calls. {} confirmed file changes (most recent shown): {}.\nRemaining: check the original requirements against current files and finish missing work. Verify: {}. Edits do not establish that tests passed. Do not repeat completed actions.",
        changes.len(), if details.is_empty() {"none".to_owned()} else {details.join(" | ")},
        remaining(history[user]["content"].as_str().unwrap_or_default())
    );
    let mut renewed = Vec::with_capacity(history.len());
    for (i, m) in history.iter().enumerate() {
        if i == anchor + 1 {
            let mut result = m.clone();
            result["content"] = json!(note);
            renewed.push(result);
        } else if i == anchor || !indices.iter().any(|&j| i == j || i == j + 1) {
            renewed.push(m.clone());
        }
    }
    if renewed.len() > 128 || json!(&renewed).to_string().len() >= json!(&history).to_string().len()
    {
        return false;
    }
    *history = renewed;
    true
}
