// SPDX-License-Identifier: GPL-3.0-or-later
use crate::client::ToolCallItem;
use crate::tools::ToolExecutor;

/// Whether the user must approve this call.  `call` must already have been
/// through [`ToolExecutor::resolve_call`].
pub(super) fn needs_confirm(call: &ToolCallItem, exec: &ToolExecutor) -> bool {
    match call.function.name.as_str() {
        "write_file" | "patch_file" | "delete_file" | "move_file" | "append_file"
        | "insert_after_line" | "write_todos" | "save_memory" => exec.confirm_writes,
        "run_shell" => exec.confirm_shell,
        _ => false,
    }
}

/// Make invisible characters visible, so that what the user approves is what
/// will run.  Newlines are kept; the prompt area is multi-line.
fn visible(s: &str) -> String {
    s.chars()
        .flat_map(|c| {
            let hidden = (c.is_control() && c != '\n')
                || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}'
                    | '\u{2060}'..='\u{2069}' | '\u{FEFF}');
            let escaped = hidden.then(|| c.escape_default());
            let plain = (!hidden).then_some(c);
            escaped.into_iter().flatten().chain(plain)
        })
        .collect()
}

pub(super) fn fmt_confirm_prompt(call: &ToolCallItem) -> String {
    let args: serde_json::Value =
        serde_json::from_str(&call.function.arguments).unwrap_or_default();
    let arg = |key: &str, default: &str| visible(args[key].as_str().unwrap_or(default));
    match call.function.name.as_str() {
        "write_file" => format!("Write to {}?", arg("path", "?")),
        "patch_file" => format!("Patch {}?", arg("path", "?")),
        "append_file" => format!("Append to {}?", arg("path", "?")),
        "insert_after_line" => format!("Insert into {}?", arg("path", "?")),
        "delete_file" => format!("Delete {}?", arg("path", "?")),
        "move_file" => format!("Move {} → {}?", arg("src", "?"), arg("dst", "?")),
        "write_todos" => format!("Overwrite {} with a task list?", arg("file", "TODO.md")),
        "save_memory" => format!("Save a note to {}?", arg("file", "SHIO.md")),
        "run_shell" => format!("Run: {}?", arg("command", "?")),
        name => format!("Execute {}?", visible(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::ToolCallFunction;

    fn prompt(name: &str, args: serde_json::Value) -> String {
        fmt_confirm_prompt(&ToolCallItem {
            id: "x".into(),
            kind: "function".into(),
            function: ToolCallFunction {
                name: name.into(),
                arguments: args.to_string(),
            },
        })
    }

    #[test]
    fn prompt_names_the_target_of_every_writing_tool() {
        for name in ["append_file", "insert_after_line"] {
            let p = prompt(name, serde_json::json!({ "path": "a.rs" }));
            assert!(p.contains("a.rs"), "{p}");
        }
        for (name, default) in [("write_todos", "TODO.md"), ("save_memory", "SHIO.md")] {
            assert!(prompt(name, serde_json::json!({})).contains(default));
            let p = prompt(name, serde_json::json!({ "file": "src/main.rs" }));
            assert!(p.contains("src/main.rs"), "{p}");
        }
    }

    #[test]
    fn prompt_escapes_invisible_characters_but_keeps_lines() {
        let args = serde_json::json!({ "command": "ls\nrm\r\u{1b}[2K\u{202e}é" });
        assert_eq!(
            prompt("run_shell", args),
            "Run: ls\nrm\\r\\u{1b}[2K\\u{202e}é?"
        );
    }
}
