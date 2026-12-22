// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::client::{FunctionSpec, ToolCallItem, ToolDef};
use crate::ruby::vm::ShioVm;

#[cfg(test)]
mod executor_tests;
#[cfg(test)]
mod filesystem_mutation_tests;
mod infer;
#[cfg(test)]
mod insert_after_line_tests;
#[cfg(test)]
mod lsp_vm_tests;
#[cfg(test)]
mod memory_todo_tests;
#[cfg(test)]
mod patch_tests;
#[cfg(test)]
mod read_file_tests;
#[cfg(test)]
mod search_tests;
mod shell;
#[cfg(test)]
mod shell_vm_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod vm_smoke_tests;
mod web;
#[cfg(test)]
mod web_vm_tests;
#[cfg(test)]
mod write_append_tests;
use infer::infer_tool_name_from_args;
pub(crate) use shell::check_shell_policy;
pub(crate) use web::{
    http_client, is_private_host, percent_decode, pinned_client, resolve_public, strip_html,
};

// ── Executor ─────────────────────────────────────────────────────────────────

/// Fallback cap used when no context size is known.
/// At startup this is overridden to `ctx_size * 4 * 75 / 100` so the
/// limit automatically scales with the configured context window.
pub const DEFAULT_MAX_TOOL_RESULT_CHARS: usize = 24_000;

#[derive(Clone)]
pub struct ToolExecutor {
    pub confirm_writes: bool,
    pub confirm_shell: bool,
    /// LSP server overrides from `[lsp.servers]` in `shio.toml`.
    pub lsp: std::collections::HashMap<String, String>,
    /// Maximum characters returned from a single tool call before truncation.
    /// Computed from `ctx_size` at startup so the cap scales with the context window.
    pub max_tool_result_chars: usize,
    /// If non-empty, only commands whose first token matches are allowed.
    pub shell_allowlist: Vec<String>,
    /// Commands whose first token matches are rejected.
    pub shell_denylist: Vec<String>,
    /// mRuby VM for Ruby-hosted tool handlers (Phase B+).
    pub(crate) vm: Arc<Mutex<ShioVm>>,
    /// Names registered in the VM, cached so calls can be resolved without
    /// waiting on the VM lock (a tool may be holding it).
    tool_names: Arc<HashSet<String>>,
}

impl ToolExecutor {
    /// Create a new `ToolExecutor` with default settings.
    ///
    /// Returns an error if the mRuby VM fails to initialise.
    pub fn try_new() -> anyhow::Result<Self> {
        let mut vm = ShioVm::new()?;
        let tool_names = vm.tool_schemas()?.into_iter().map(|(n, _, _)| n).collect();
        Ok(Self {
            confirm_writes: false,
            confirm_shell: false,
            lsp: std::collections::HashMap::new(),
            max_tool_result_chars: DEFAULT_MAX_TOOL_RESULT_CHARS,
            shell_allowlist: Vec::new(),
            shell_denylist: Vec::new(),
            vm: Arc::new(Mutex::new(vm)),
            tool_names: Arc::new(tool_names),
        })
    }
}

impl ToolExecutor {
    /// Rewrite a model-emitted call into the exact call that will be executed:
    /// nested arguments are unwrapped and an unknown tool name is replaced by
    /// the one inferred from its arguments.
    ///
    /// Every policy decision (plan mode, confirmation, prompts) must be made on
    /// the resolved call — otherwise `bash {"command": …}` would be judged as an
    /// unknown tool but executed as `run_shell`.  Resolving twice is a no-op.
    pub fn resolve_call(&self, call: &ToolCallItem) -> ToolCallItem {
        let mut resolved = call.clone();
        let Ok(args) = parse_call_args(call) else {
            return resolved; // execute_quiet reports the parse error
        };
        let mut args = unwrap_nested_tool_args(args, &call.function.name);
        if !self.tool_names.contains(&call.function.name)
            && let Some(inferred) = infer_tool_name_from_args(&args)
        {
            resolved.function.name = inferred.to_string();
            args = unwrap_nested_tool_args(args, inferred);
        }
        resolved.function.arguments = args.to_string();
        resolved
    }

    /// Execute a tool call without producing any terminal output.
    /// Confirmation must be handled externally before calling this.
    /// Used by the TUI agent loop where stderr would corrupt the display.
    pub fn execute_quiet(&self, call: &ToolCallItem) -> String {
        let call = self.resolve_call(call);
        if let Err(message) = parse_call_args(&call) {
            return message;
        }
        self.configure_native_context();
        match self.vm.lock() {
            Ok(mut vm) => vm.call_tool(&call.function.name, &call.function.arguments),
            Err(_) => "Error: VM mutex poisoned".to_string(),
        }
    }

    fn configure_native_context(&self) {
        if let Ok(lsp_config_json) = serde_json::to_string(&self.lsp) {
            crate::ruby::native::set_tool_context(crate::ruby::native::NativeToolContext {
                lsp_config_json: &lsp_config_json,
                shell_allowlist: &self.shell_allowlist,
                shell_denylist: &self.shell_denylist,
            });
        }
    }
}

fn parse_call_args(call: &ToolCallItem) -> Result<Value, String> {
    serde_json::from_str(&call.function.arguments)
        .map_err(|e| format!("Error parsing arguments: {e}"))
}

fn unwrap_nested_tool_args(mut args: Value, name: &str) -> Value {
    // Some local models wrap all arguments under the function name, e.g.
    // {"patch_file": {"path": "..."}} instead of {"path": "..."}. Unwrap until
    // the arguments are bare so the confirmation prompt can show them.
    loop {
        match &mut args {
            Value::Object(map) if map.len() == 1 => match map.get_mut(name) {
                Some(inner) if inner.is_object() => args = inner.take(),
                _ => return args,
            },
            _ => return args,
        }
    }
}

impl ToolExecutor {
    /// Returns tool definitions sourced from the Ruby VM.
    pub fn tool_defs(&self) -> Vec<ToolDef> {
        match self.vm.lock() {
            Ok(mut guard) => match guard.tool_schemas() {
                Ok(schemas) => schemas
                    .into_iter()
                    .map(|(name, desc, params)| ToolDef {
                        kind: "function",
                        function: FunctionSpec {
                            name,
                            description: desc,
                            parameters: params,
                        },
                    })
                    .collect(),
                Err(e) => {
                    warn_tool(&format!("tool_defs: schema export failed: {e}"));
                    vec![]
                }
            },
            Err(e) => {
                warn_tool(&format!("tool_defs: VM lock poisoned: {e}"));
                vec![]
            }
        }
    }
}

fn warn_tool(message: &str) {
    // If a `log` backend is wired up to receive shio::tools warnings, route
    // through it so callers can capture or redirect; otherwise fall back to
    // stderr so the warning is still visible in plain CLI use.
    if log::log_enabled!(target: "shio::tools", log::Level::Warn) {
        log::warn!(target: "shio::tools", "{message}");
    } else {
        eprintln!("{}", format_tool_warning(message));
    }
}

fn format_tool_warning(message: &str) -> String {
    format!("[shio] {message}")
}
