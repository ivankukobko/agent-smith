# Editors (ACP)

[← README](../README.md)

`smith acp` speaks the [Agent Client Protocol](https://agentclientprotocol.com) (v1) on stdin/stdout. The editor
starts it, opens a session per chat, and shows tool calls, streamed answers and permission prompts in its own UI.
Any ACP client works: Zed, JetBrains IDEs, Neovim (CodeCompanion, avante.nvim) and Emacs (agent-shell). The
bundled terminal UI drives the same core.

- Each session loads config for the editor's project directory, so project config and `smith trust` apply as in
  the terminal.
- Diagnostics go to stderr (the editor's agent log); stdout carries only protocol messages.
- **Use the full path to `smith`**: GUI editors often don't see your shell's `PATH`. With the Docker wrapper
  that's `~/.local/bin/smith`; it mounts the git repository of the directory the editor starts it in.

Sections: [Zed](#zed) · [Neovim](#neovim-codecompanion) · [What works](#what-works)

## Zed

Agent Settings → External Agents → Add Custom Agent, or in `settings.json`:

```json
{
  "agent_servers": {
    "agent-smith": {
      "type": "custom",
      "command": "/Users/you/.local/bin/smith",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

Start a thread from the Agent Panel's new-thread menu. `dev: open acp logs` shows the raw messages.

## Neovim (CodeCompanion)

With [CodeCompanion](https://github.com/olimorris/codecompanion.nvim):

```lua
require("codecompanion").setup({
  adapters = {
    acp = {
      smith = function()
        return require("codecompanion.adapters").extend("opencode", {
          name = "smith",
          formatted_name = "Agent Smith",
          commands = { default = { vim.fn.expand("~/.local/bin/smith"), "acp" } },
        })
      end,
    },
  },
  interactions = { chat = { adapter = "smith" } },
})
```

## What works

**In the chat:**

- streamed answers and thinking;
- tool calls with titles, kinds and file locations;
- edits as diffs (the editor draws them from the whole file before and after);
- how full the context is (and the cost, for priced models) for the editor's meter;
- permission requests (allow once / always allow for the session / reject);
- `session/cancel` (a prompt sent right after a cancel waits for it);
- images and attached files;
- limit/stuck stop reasons shown to the user;
- `/goal`, `/compact`, `/context [all]` (what fills the context window, by category, as a text table; no model call) and your [custom commands](customizing.md#custom-commands). A project command can't take the place of a built-in one.

**Saved chats.** Chats are saved as in the [terminal UI](terminal-ui.md#saved-conversations), titled by their
first prompt. The editor's history lists them (`session/list`), reopens one with its messages shown again
(`session/load`) or without (`session/resume`), and deletes it (`session/delete`). The terminal UI's `/resume`
finds editor chats too, and the other way round.

**Files and terminals through the editor.** When the editor offers them, `read_file`, `edit_file` and
`write_file` see and change the editor's buffers, unsaved changes included, instead of the file behind its back.
Paths are still checked by smith first. Commands run in the editor's terminal and show there live, still inside
the sandbox and with the same clean environment (smith starts them as `smith __sandbox-exec --b64 …`, or through
`env -i` when no sandbox is in use).

**Pickers.** The editor's pickers switch the mode (ask, auto-edit, auto, plan, read-only), the model (the ones
`/model` would list: configured providers and what local servers have) and the effort, as ACP config options
(`session/set_config_option`; the mode also through `session/set_mode` for editors without them). A change made
while a prompt runs takes effect when it ends. After a model switch the editor's context meter shows the new
model's window.

**No model set up yet.** An editor can't show smith's first-run list, so a new chat starts on a model smith
finds: one a local server has loaded, else another on this machine (Ollama, LM Studio), else a hosted one whose
key is in the environment. The chat says which. The first model you pick in the editor's model menu is saved
as `default_model`. If nothing is found, the error says what to set up; running `smith` once in a terminal
lets you [pick a model or paste an API key](terminal-ui.md#first-run).

**MCP servers from the editor** are started too: see [MCP](mcp.md#servers-from-your-editor).
