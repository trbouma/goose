//! Recognize common developer inspections without running shell commands.
//! All hints are derived from the outgoing history, never from the journal.
use serde_json::{json, Value};

struct Read {
    file: String,
    first: u32,
    last: u32,
}

fn inspection(pair: &[Value]) -> Option<Read> {
    let [call, result] = pair else { return None };
    let [tool] = call.get("tool_calls")?.as_array()?.as_slice() else {
        return None;
    };
    if call["role"] != "assistant"
        || result["role"] != "tool"
        || tool.get("id")?.as_str()? != result.get("tool_call_id")?.as_str()?
        || !matches!(
            tool["function"]["name"].as_str()?,
            "shell" | "developer__shell"
        )
    {
        return None;
    }
    let output = result["content"].as_str()?;
    if output.trim().is_empty()
        || output.starts_with("The tool call returned")
        || output.contains("Command exited with code")
        || output.contains("Command timed out")
    {
        return None;
    }
    let args: Value = serde_json::from_str(tool["function"]["arguments"].as_str()?).ok()?;
    let command = args["command"].as_str()?;
    if command.contains(['\n', '\r', '#']) {
        return None;
    }
    let parts = shell_words::split(command).ok()?;
    let (dir, cmd) = match parts.as_slice() {
        [cd, dir, and, rest @ ..] if cd == "cd" && and == "&&" => (dir.as_str(), rest),
        rest => ("", rest),
    };
    let (file, first, last) = match cmd {
        [cat, file] if cat == "cat" => (file, 1, u32::MAX),
        [head, n, count, file] if head == "head" && n == "-n" => (file, 1, count.parse().ok()?),
        [sed, n, expr, file] if sed == "sed" && n == "-n" => {
            let (a, b) = expr.strip_suffix('p')?.split_once(',')?;
            (file, a.parse().ok()?, b.parse().ok()?)
        }
        [awk, expr, file] if awk == "awk" => {
            let (a, b) = expr
                .strip_prefix("NR>=")?
                .strip_suffix(r#" {printf "%d: %s\n", NR, $0}"#)?
                .split_once(" && NR<=")?;
            (file, a.parse().ok()?, b.parse().ok()?)
        }
        _ => return None,
    };
    if first == 0
        || first > last
        || file.starts_with('-')
        || file.is_empty()
        || !file
            .chars()
            .chain(dir.chars())
            .all(|c| c.is_ascii_alphanumeric() || "._-/ ".contains(c))
    {
        return None;
    }
    let file = file.strip_prefix("./").unwrap_or(file);
    let file = if dir.is_empty() || file.starts_with('/') {
        file.to_owned()
    } else {
        format!("{dir}/{file}")
    };
    Some(Read { file, first, last })
}

// Count a repeat when at least half the range has already been requested.
// Adjacent sections that share just one boundary line should not trigger it.
fn progress(reads: &[Read]) -> Option<String> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut repeats = 0;
    for read in reads {
        let mut merged = (read.first, read.last);
        let mut overlap = 0;
        ranges.retain(|&(a, b)| {
            if a > merged.1.saturating_add(1) || b.saturating_add(1) < merged.0 {
                return true;
            }
            overlap += b.min(read.last).saturating_sub(a.max(read.first) - 1);
            merged = (merged.0.min(a), merged.1.max(b));
            false
        });
        if overlap > (read.last - read.first) / 2 {
            repeats += 1;
        }
        ranges.push(merged);
    }
    if repeats == 0 {
        return None;
    }
    ranges.sort_unstable();
    let spans = ranges
        .iter()
        .take(5)
        .map(|&(a, b)| {
            if b == u32::MAX {
                "whole file".into()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect::<Vec<String>>()
        .join(", ");
    let more = if ranges.len() > 5 { " and more" } else { "" };
    Some(format!(
        "{} consecutive reads of the same file, {repeats} overlapping. Requested ranges: {spans}{more}.",
        reads.len()
    ))
}

pub(super) fn reported_edit(pair: &[Value]) -> bool {
    let Some([tool]) = pair[0]["tool_calls"].as_array().map(Vec::as_slice) else {
        return false;
    };
    pair[0]["role"] == "assistant"
        && pair[1]["role"] == "tool"
        && tool["id"].is_string()
        && tool["id"] == pair[1]["tool_call_id"]
        && matches!(
            tool["function"]["name"].as_str(),
            Some("edit" | "write" | "developer__edit" | "developer__write")
        )
        && pair[1]["content"].as_str().is_some_and(|text| {
            ["Edited ", "Wrote ", "Created "]
                .iter()
                .any(|prefix| text.starts_with(prefix))
        })
}

// Retain the latest repeated run across subsequent edits, without treating
// a post-edit verification read as a repeat of the pre-edit contents.
fn latest_run(messages: &[Value]) -> Option<(usize, usize, String)> {
    let mut cursor = messages.len();
    while cursor >= 2 {
        let end = cursor - 1;
        let mut reads = Vec::new();
        for pair in messages[..cursor].rchunks_exact(2) {
            let Some(read) = inspection(pair) else { break };
            if reads.first().is_some_and(|r: &Read| r.file != read.file) {
                break;
            }
            reads.push(read);
        }
        if reads.is_empty() {
            cursor -= 1;
            continue;
        }
        cursor -= 2 * reads.len();
        reads.reverse();
        if let Some(note) = progress(&reads) {
            return Some((cursor, end, note));
        }
    }
    None
}

pub(super) fn summarize(messages: &mut [Value], bound: u64, target: u64) {
    let after_user = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .map_or(0, |i| i + 1);
    let messages = &mut messages[after_user..];
    let Some((start, end, summary)) = latest_run(messages) else {
        return;
    };
    let edits = messages
        .windows(2)
        .filter(|pair| reported_edit(pair))
        .count();
    let advice = if end + 1 == messages.len() {
        " No edit in this run. Advance the task or identify the missing detail before reading again."
    } else {
        " Earlier reads may be stale."
    };
    let note = format!("[Goose progress: {summary} Edit/write confirmations since last user message: {edits}.{advice}]");
    let mut needed = (bound + note.len() as u64 + 2).saturating_sub(target);
    let mut saved = 0;
    // Preserve the newest result verbatim and keep all tool IDs and arguments.
    for i in (start + 1..end).step_by(2) {
        let Some(text) = messages[i]["content"].as_str() else {
            continue;
        };
        let duplicate = (i + 2..=end)
            .step_by(2)
            .any(|j| messages[j]["content"] == text);
        let excerpt = if duplicate {
            "[Identical output repeated below]".to_string()
        } else if needed > 0 && text.len() > 256 {
            format!(
                "{}\n[... earlier inspection omitted ...]\n{}",
                text.get(..text.floor_char_boundary(80)).unwrap_or_default(),
                text.get(text.ceil_char_boundary(text.len() - 80)..)
                    .unwrap_or_default()
            )
        } else {
            continue;
        };
        let replacement = json!(excerpt);
        let reduction = messages[i]["content"]
            .to_string()
            .len()
            .saturating_sub(replacement.to_string().len());
        if reduction > 0 {
            saved += reduction;
            needed = needed.saturating_sub(reduction as u64);
            messages[i]["content"] = replacement;
        }
    }
    if saved as u64 + target.saturating_sub(bound) >= note.len() as u64 + 2 {
        let text = messages[end - 2]["content"].as_str().unwrap_or_default();
        messages[end - 2]["content"] = json!(format!("{text}\n{note}"));
    }
}
