# Noesys

A terminal coding agent written in Rust. It reads, searches and edits code, runs
shell commands, keeps a task list, delegates research to sub-agents, and talks to
**any** model through a router: Anthropic, OpenAI, OpenRouter, Groq, vLLM, LM Studio,
Ollama, or a local llama.cpp server, with aliases, retries and fallback chains.
`noesys serve` adds a **web UI** in the style of Open WebUI (chat history, model
picker, Markdown, connections and settings) with an Agent mode that does the coding
work in the browser, plus an **OpenAI-compatible gateway** so Open WebUI (or
anything else) can use the same routing table as one connection.

## Where it comes from

Noesys began with reading the source of Open WebUI Desktop 0.1.4. Desktop turned out to be
an Electron launcher, not the chat app itself:

| Open WebUI Desktop (Electron/TS) | Noesys (Rust) |
|---|---|
| `utils/index.ts` installs Python + `uv`, `pip install open-webui`, runs `open-webui serve` | no Python: one static binary |
| `utils/llamacpp.ts` runs `llama-server` on port 18881 (OpenAI-compatible) | `llamacpp` provider preset pointing at the same port |
| `huggingface.ts` downloads GGUF models | use llama.cpp / Ollama for local models |
| Connections UI: OpenAI-compatible endpoints + keys | `[providers.*]` in `config.toml` |
| `AppConfig` JSON (port, env vars, llama.cpp options) | layered TOML config (`~/.noesys` + project `.noesys`) |
| `ManagedService` (start/stop/readiness of child processes) | `Bash` tool with timeouts and kill-on-drop |
| Chat UI (Open WebUI, Svelte + Python) | built-in web UI served by the same binary, plus a terminal REPL |
| — | `noesys serve`: routing gateway Open WebUI can connect to |

Nothing is copied from Open WebUI's AGPL code; Noesys is a new implementation.

## Build (Windows)

Requires Rust (`rustup`, GNU toolchain) and MinGW-w64 at `~/winlibs` (WinLibs):

```powershell
.\build.ps1 -Release        # -> .\bin\noesys.exe
.\build.ps1 -Test           # unit tests + debug build
```

With Visual Studio Build Tools installed you can instead use the MSVC toolchain and
plain `cargo build --release`. For Linux, see [below](#linux).

### Test the web UI

```powershell
.\test-ui.ps1                 # all tests, about half a minute after the build
.\test-ui.ps1 -Only approval  # only tests whose name contains "approval"
```

Needs Node.js 22 or newer and Chrome or Edge (`NOESYS_TEST_BROWSER` can name another
Chromium). The tests click through the real page in a headless browser and call the
API behind it, against a pretend model provider and a temporary `NOESYS_HOME`: your
chats, settings and keys are not used. They are in [tests/ui](tests/ui): add page
checks to `page-checks.mjs` and API checks to `server-checks.mjs`. On Linux, run
`node tests/ui/run.mjs target/debug/noesys`.

## Installer (Windows)

```powershell
winget install JRSoftware.InnoSetup      # once
.\installer.ps1                          # -> .\dist\Noesys-0.1.0-Setup.exe
```

`installer.ps1` runs the release build and then compiles
[installer/noesys.iss](installer/noesys.iss) with Inno Setup. The setup installs per
user into `%LOCALAPPDATA%\Programs\Noesys` (no admin prompt; an all-users install is
offered in the dialog), adds Start Menu and optional desktop shortcuts, and
registers an uninstaller that can also delete `~/.noesys`. It warns when the
WebView2 Runtime is missing. The current packaged build is version 0.1.0.

### Coming from Lumen

Noesys used to be called Lumen. The setup uninstalls Lumen 0.1.9 and leaves your data alone
(uninstall an older Lumen yourself, and keep the data if it asks). The first time Noesys
starts, it renames the data folder `~/.lumen` to `~/.noesys`, with your chats, settings and
keys in it. If Lumen is open at that moment, Noesys may have to work in the old folder and
rename it another time. Backups made by Lumen, a project's `.lumen` folder, `LUMEN.md`
files and the `LUMEN_HOME` variable keep working.

## Linux

The [releases](../../releases) have two packages for Linux, both for 64-bit PCs (x86-64):

- **Debian, Ubuntu, Mint** and others made from them: `noesys_0.1.0_amd64.deb`. Open it with the
  software center, or run `sudo apt install ./noesys_0.1.0_amd64.deb` in the folder it is in.
  Noesys is then in the applications menu, and `noesys` starts the agent in the terminal.
- **Any other distribution**: `Noesys-0.1.0-x86_64.AppImage`, one file that needs no installation.
  Allow it to run (in the file's properties, or with `chmod +x`) and double-click it. In a terminal
  it takes the same options as the `noesys` command: `./Noesys-0.1.0-x86_64.AppImage -C ~/project`
  starts the agent there. If nothing opens, the terminal also shows why: usually FUSE is missing,
  which is in the `fuse3` package.

Noesys opens in your browser and keeps running when you close the tab. To end it, click your name at
the bottom left and choose **Quit Noesys**. Do the same after an update, then open it again. It
knows the `PATH` and the API keys that your shell sets, also from `~/.bashrc`. Three things are only
there on Windows so far: a window of its own, the folder picker (type the path instead) and the
planner's reminders.

Do other people log in to the same computer? Then set `api_key` under `[serve]` in
`~/.noesys/config.toml` first. They can reach `127.0.0.1` too, and without a key whoever opens the
web UI can run commands as you.

`.\linux.ps1` builds both on a Windows PC, into `dist`. To build on Linux itself, install Rust, a C
compiler, `pkg-config` and OpenSSL's headers (`libssl-dev` on Debian and Ubuntu), then run
`cargo build --release`.

## Configure

```powershell
.\bin\noesys.exe init          # writes ~/.noesys/config.toml
$env:ANTHROPIC_API_KEY = "..." # or OPENROUTER_API_KEY / OPENAI_API_KEY
```

On Linux: `noesys init` and `export ANTHROPIC_API_KEY="..."`.

Model specs are `provider/model` (everything after the first `/` goes to the
provider unchanged, so `openrouter/anthropic/claude-opus-5.5` works) or an alias.

```toml
model = "anthropic/claude-opus-5-5"
fast_model = "anthropic/claude-haiku-5-5"   # sub-agents + compaction

[aliases]
local = "llamacpp/default"

[fallbacks]   # tried in order after retries fail (429 / 5xx / network)
"anthropic/claude-opus-5-5" = ["openrouter/anthropic/claude-opus-5.5", "local"]

[climb]   # cheapest first; choose "Climb" in the web UI
models = ["haiku", "sonnet", "opus"]

[prices."groq/some-model"]   # dollars per million tokens, for the cost estimates
input = 0.5
output = 0.8

[context_windows]   # tokens; for models that differ from context_window (180000)
"llamacpp/default" = 32768

[providers.groq]
kind = "openai"
base_url = "https://api.groq.com/openai/v1"
api_key_env = "GROQ_API_KEY"

[search]   # the agent's WebSearch tool
enabled = true
provider = "brave"   # brave | tavily | searxng
results = 5          # at most 20

[search.brave]   # or [search.tavily]
api_key_env = "BRAVE_API_KEY"   # or api_key

[search.searxng]
base_url = "http://127.0.0.1:8888"
```

**Project settings.** A project can have its own `.noesys/config.toml`, read when Noesys is
started in its folder. Projects come from other people too, so only the harmless settings
count there: models, aliases, fallbacks, Climb, sizes and limits, and `deny` rules, which add
to yours. Connections, web search, `allow` rules, the approval mode, prices, `[serve]` and
`[env]` are ignored (the terminal says so) unless you list the folder, or one above it, in your own
`~/.noesys/config.toml`:

```toml
trusted_folders = ["C:/work/my-project"]
```

Provider options: `kind` (`openai` | `anthropic`), `enabled` (default true), `base_url`, `api_key_env` /
`api_key`, `headers`, `extra_body` (merged into each request), `models` (advertised
by the gateway), `max_tokens_field`, `timeout_secs` (the longest silence before
giving up, default 600; a reply may take longer); Anthropic only: `thinking`,
`effort`, `api_version`, `server_fallbacks`.

**Context size.** Before a conversation fills 85% of the model's context, Noesys
replaces it with a summary. `context_window` is the size for every model;
`[context_windows]` sets it for one `provider/model` or alias, which also limits
`max_tokens` to a quarter of it. Set it for local models, to the size the server was
started with. Agent mode needs about 16k or more: its instructions and tools alone take
roughly 6k, and each MCP server adds to that.

**Prompt caching.** Requests to Anthropic connections mark the instructions, the tools
and the conversation so far for caching, so a long chat or a task with many steps pays
the much lower cache price for what the model has read before. The cache lasts about
five minutes between requests. Other providers cache by themselves or not at all.

Put project-specific instructions in `NOESYS.md` or `AGENTS.md` (also reads
`CLAUDE.md`, and the older names `LUMEN.md` and `ORION.md`) at the repo root; they are
added to the system prompt.

## Use

```powershell
noesys                                   # interactive
noesys -m local                          # pick a model / alias
noesys -p "why does the build fail?"     # one-shot, prints the answer
noesys -c                                # continue the last session here
noesys --permission-mode accept-edits    # ask only for shell / network
noesys models                            # providers, routes, live model lists
noesys serve                             # web UI + gateway on http://127.0.0.1:4141
```

### Web UI

`noesys serve` (optionally `-C <folder>` for the default working folder, `--port`,
`--host`) and open http://127.0.0.1:4141/.

- **Sidebar**: new chat, search, chats grouped by date with pinned chats first;
  per-chat menu to rename, pin, export as Markdown, archive or delete.
- **Header**: a searchable model picker (every connection's live model list plus
  your aliases; type any `provider/model` to use it as is, arrow keys and Enter
  work) with **Set as default**, the **Agent / Chat** switch, and token usage.
- **Message box**: **+** opens attachments and image generation. In Agent mode the
  folder chip changes the working folder and the shield chip sets when the agent
  asks first. A new chat shows the model name and the message box in the middle of
  the page, with suggestions below, as in Open WebUI.
- **Side panel** (the button at the top right, or Ctrl+Shift+E), as in Claude Desktop:
  - *Environment*: the working folder (click to choose another in Windows' folder picker;
    from another computer you type the path), its Git branch, the instructions the agent follows
    there (click to write the folder's `NOESYS.md`), and memory.
  - *Context*: how full the model's context is; open it for the tokens and Compact.
  - *Connectors*: the MCP servers, each with a switch.
  - *Outputs* and *Changes*: the files this chat made, and a diff of everything
    it changed in its folder, by commands and MCP tools too (limits: see *Revert*).
- **Projects** (sidebar → Projects, as in Claude): group chats under a name and
  description. Each project has **instructions** and **knowledge** (text files up
  to 1 MB each, and the text of PDF and Word files; 200k characters in total), both sent with every message of its
  chats, and default mode, model and folder for its new chats. The list page has
  search, sort, pin, archive and delete (deleting removes the project's chats
  too). A chat's ⋯ menu adds it to a project or moves it out; chats in a project
  show its name in the header. Stored in `~/.noesys/webui/projects/<id>/`.
- **Local profile, no account**: on first start Noesys asks only for a name (and an
  optional photo); change both any time in *Settings → Account*. Nothing leaves this computer.
- **Backup & restore** (*Settings → Account → Backup*): one `.zip` with chats and their
  images, generated images, projects, profile and settings, memory, the planner, skills, MCP servers,
  connections, terminal sessions and spending. API keys and tokens are left out unless you tick
  *Include API keys and tokens*; restoring such a backup keeps the keys already on the
  computer. Restore replaces files with the same name (calls in the spending ledger are added, not replaced) and first saves the current data
  to `~/.noesys/backups/before-restore-<time>.zip`. The welcome screen can restore too.
- **Desktop app** (like Claude Desktop): `noesys app`, or `bin\noesys-desktop.exe` without a
  console, opens Noesys in its own window (WebView2, built into Windows 11) with the
  server running inside the app on 127.0.0.1:4142. Closing the window quits it; size
  and position are remembered; links to other sites open in your browser.
  `noesys app --install` adds Noesys to the Start Menu and the desktop. Keep
  `WebView2Loader.dll` next to `noesys.exe` (`build.ps1` copies it to `bin`).
  On Linux it opens in your browser instead, and *Quit Noesys* in the menu behind your name ends it.
- **MCP servers** (Model Context Protocol, as in Claude Desktop and Claude Code):
  connect local servers (stdio: a command such as `npx -y @modelcontextprotocol/server-github`)
  or remote ones (Streamable HTTP, with headers such as `Authorization`), and their
  tools join the agent's as `mcp__<server>__<tool>`. *Settings → MCP* adds, edits,
  reconnects, turns off and removes servers, shows each server's status, error and
  tools, turns single tools off, and takes a pasted `mcpServers` JSON from Claude
  Desktop, Cursor or a README. MCP tools ask before running (they can do anything)
  unless the server marks them read-only. Stored in `~/.noesys/mcp.json`; in the
  terminal, `/mcp` lists servers and `/mcp reload` re-reads the file. Agent mode only.
- **Memory** (as in ChatGPT and Claude): Noesys remembers short facts about you
  (preferences, background, ongoing work) across chats. Say *remember that…* in a
  chat and it saves one with its `Memory` tool (a small *Memory updated* line shows
  it); it also updates or forgets them when you ask. Memories go into the system
  prompt of every chat, so they are capped (500 characters each, 8,000 in total).
  *Settings → Personalization* turns memory or self-saving off and lists, adds,
  edits and deletes memories. In Chat mode a model without tool support still gets
  the memories, just not the tool. Stored in `~/.noesys/memory.json`.
- **Planner** (sidebar → Planner): your tasks and events in one place.
  - *Ask in any chat*, in both modes: *what's on tomorrow?*, *add a task to pay the rent by
    Friday*, *move the dentist to 3 pm*, *what is left in the Garden project?* The model looks
    things up with its `Planner` tool, so nothing of the planner is sent until it is needed; what it
    reads goes to the model's provider. It changes things without asking, each change shows as a line
    in the chat, and what it deletes goes to the trash (single subtasks are deleted at once). *Settings
    → Personalization* makes the planner read-only for the model or turns it off. It needs a model
    with tool support.
  - *A task* has a status, a priority, a start and a due date, a project, tags, a description
    (Markdown), subtasks and comments. A click on it opens a panel with all of that; each change is
    saved at once. An event has a start, an end, a project, tags, a description and comments.
  - *Today*: what is overdue, what is on today, and the next 7 days.
  - *List*: a table. Click a cell to edit it, a column's name to sort, the pencil (or F2) to rename.
  - *Board*: by status. Drag a card or use its ⋯ menu; each column has a field to add a task.
  - *Calendar*: a month with your events, and the tasks on the day they are due. Click a day to add a
    task, drag something to another day to move it. On a phone, tap a day to see what is on it.
  - List, Board and Calendar share the search and the filters (status, priority, due date, project,
    tags). The ⋯ beside a tag, where you choose tags, renames, colours or deletes it everywhere.
  - *Projects*: a project's page lists its open tasks and coming events. Deleting a project keeps
    its tasks.
  - *Reminders*: a Windows notification 15 minutes before a task or an event with a time, and one at
    9:00 with what is due that day and what is overdue. A click opens it. They come while Noesys is
    open, also minimized (or while `noesys serve` runs); what came due while it was closed is made up
    for at the next start. Change the times, try one or turn them off in *Settings → Personalization*.
  - Events can't repeat yet. Stored in `~/.noesys/planner/planner.json`; it is
    part of a backup, and two running copies of Noesys can change it at the same time.
- **Skills** (as in Claude): a skill is a folder with a `SKILL.md` (front matter with
  `name` and `description`, then instructions; the folder may hold scripts and
  references). Type `/` in the message box to pick one, or `/name arguments` to run
  it (`$ARGUMENTS` in the instructions is replaced). The agent also sees every
  skill's name and description and loads one with the `Skill` tool when your request
  matches; `disable-model-invocation: true` leaves a skill to you alone.
  *Settings → Skills* creates, edits, turns off and deletes skills, and also loads
  the ones in `~/.claude/skills` (on by default; turn it off in that tab). Yours live in `~/.noesys/skills/<name>/`; a project
  can add its own in `.noesys/skills` (or `.claude/skills`) in its folder.
- **Agent mode** runs the full tool loop in the chosen folder. Tool calls stream in
  as collapsible cards (Edit shows a diff); actions that need approval show an
  inline card: Allow, Always allow (for this chat), or Deny with an instruction
  for the model. The task list appears above the composer.
- **Chat mode** is a plain conversation with no tools.
- **Proof**: a reply that changed files ends with a card that says what really shows
  the change works. Noesys writes it from what it saw, not the model:
  - the test, build and lint commands that ran, their results, and whether files were
    changed afterwards;
  - a warning when tests were removed, skipped or had their assertions changed;
  - a warning when the reply says that tests pass or that it builds, but nothing that
    ran shows it (recognised in English only).

  **Prove it** goes further: Noesys copies the folder, runs the tests there, takes the
  reply's code changes out of the copy, keeps its tests, and runs them again. Tests that
  fail only without the change prove that it works; tests that pass either way say
  nothing about it. Your files are only read, but the tests run for real, so a database
  they use is the usual one. The copy links `node_modules` and `.venv`, leaves out `.git`
  and build caches, and can be up to 500 MB. If a linked workspace package or an editable
  install leads back to your folder, tests that pass without the change count as unclear:
  they may have run the changed code. Tests belong in
  their own files, or for Rust in a `#[cfg(test)]` module at the end of the file. Proof
  sees the same changes as *Revert*, those of commands and MCP tools included.
- **Climb**: use a cheap model, and pay for a strong one only when the work needs it.
  List your models from cheap to strong in Settings → Models → Climb, then choose
  **Climb** in the model selector. Every message starts with the first model:
  - When its reply changed code, the tests decide. Noesys runs them itself if the model
    didn't (with the usual permission): the command the reply used, or the project's
    own (`cargo test`, `npm test`, `go test ./...`, `python -m pytest`).
  - When the tests or the build fail, Noesys puts the files back to how the reply found
    them, and the next model starts over, told what failed. A model that can't be
    reached is skipped the same way. The last model's work stays, whatever the tests say.
  - The reply says which models tried, about what it cost, and how much less that was
    than using the strongest model. Noesys knows the list prices of Claude models and counts
    models on this computer as free; type other prices next to the model. Sub-agents
    aren't counted here (*Spending* has them), and the saving assumes the strongest model would use as many tokens.

  Tests can only catch what they test: without any, or for questions, the first model's
  answer stands. A project whose tests already fail goes up to the last model every time
  code changes. What commands and MCP tools changed is put back too, within the limits of
  *Revert* below. In the terminal and the API, `climb` is simply the first model of the list.
- **Spending** (*Settings → Spending*): about how many dollars your model calls cost this
  month and in earlier ones, by day and by model.
  - Every call is counted once, under the model that really answered (after a fallback, the
    fallback): replies, Climb's attempts, sub-agents, summaries, titles, the terminal (also
    `/cost`) and the API. The few one-token requests that find a usable model aren't.
  - Amounts are **estimates**: the tokens the provider reported, at Claude's list prices or the
    price you set (here, or in Settings → Models → Climb), as they were when the call was made.
    Models on this computer are free. The tab says how many calls had no known price, and how
    many ended without a token count, such as a reply you stopped; neither is in the total.
    Generated images can't be priced and are not counted.
  - **Monthly limit**: *Warn* shows a line above the message box once it is reached. *Stop*
    also refuses new messages and images until you raise the limit or the month ends (on this
    computer's clock). A running reply is stopped before its next call to a model: the step it
    is in ends, and what it said and did stays in the chat, so you can go on later. Climb
    doesn't move up then and keeps the last attempt's work. The limit also holds for the
    terminal and the API. It can be passed by the calls that were already running, and calls
    without a known price don't count towards it.

  Stored in `~/.noesys/usage`: one file per month with a line per call (time, model, chat id,
  tokens, dollars), no message text. Deleting chats, also all of them, leaves it alone: the
  money is spent all the same. To clear it, delete the files.
- **Revert** a reply's file changes: a reply that changed files lists them, and
  *Revert* puts them back (files it created are deleted) after showing what happens
  to each. A file changed since is left as it is, so revert the latest reply first.
  *Undo revert* brings the changes back. Covers the file tools, commands and MCP
  tools, also of sub-agents. Reverting a regenerated reply also reverts the one it replaced. Noesys keeps the copies in `~/.noesys/changes` for
  30 days; they are not part of backups.

  To see what a command or an MCP tool changes, Noesys compares the chat's folder before and
  after it. For that it copies the folder's files to `~/.noesys/checkpoints` before the first
  command, and later only those that changed; the copies go when Noesys closes or next starts.
  Not covered:
  - files outside the chat's folder, files that Git ignores, `.git` itself (a commit or a
    switched branch stays), `node_modules`, `venv` and caches;
  - files over 10 MB, what goes beyond 300 MB in all, and folders with more than 30,000 files:
    Noesys says so when it matters;
  - what a program left running in the background writes after its command has ended.

  Noesys can't tell who changed a file while a command ran: if you, or another chat, save a
  file in the same folder at that moment, it counts as the reply's change. *Revert* lists the
  files first; Climb undoes a failed attempt without asking.
- **Write while a reply runs**: Send (or Enter) adds your message to the running reply.
  The agent reads it before its next step, so you can correct it midway; a reply that
  has no more steps ends first and your message is answered next. Until then it waits
  above the message box, where you can edit or remove it. After a Stop or an error,
  waiting messages are not sent by themselves: choose *Send now*, edit or remove them.
  They are lost if Noesys is closed.
- **Compact** (⋯ menu of the open chat) replaces the conversation with a summary to free
  up context; the menu shows how much is in use. This can't be undone, and earlier file
  changes can no longer be reverted from the chat, so export it first if you want to
  keep it.
- Edit a past message to rewind and resend from there, regenerate the last reply,
  stop a running reply (Esc), attach text files, copy messages or code blocks.
- **Branch from here** (under every message and reply) opens a new chat that holds the
  conversation up to there and leaves the original as it is, so you can try another
  direction. *Duplicate* in a chat's ⋯ menu copies all of it. The copy keeps the model,
  mode, folder, project and approval mode, but not *Never ask* or anything you allowed
  "always". Only the messages are copied: files stay as they are now, both chats work on
  the same ones, and *Revert* stays with the chat that made the changes. A chat branched
  at your own message waits for you to edit it or write more.
- **PDF and Word files**: attach or drop a `.pdf` or `.docx` (up to 20 MB) and Noesys sends
  its text, like that of a text file; project knowledge takes them too, and the agent's
  `Read` tool opens them. The text is read on this computer. Word headings, lists, tables
  and footnotes keep their shape; PDF pages are numbered, but tables come out as plain lines.
  Pictures, comments, headers and footers of Word files are left out. Noesys says so when a
  file is damaged, has a password or is a scan without text (it has no OCR), and when it kept
  only the first 500k characters. Old `.doc` files must be saved as `.docx` first.
  Each file is read in a process of its own that may take 20 seconds and 1 GB of memory, so a
  broken one can't stop Noesys.
- **Images in**: attach, paste or drop PNG, JPEG, GIF or WebP images (up to 10 per
  message) for vision models (Claude, GPT-4o and later, Gemini, Llama 3.2 Vision,
  Qwen-VL…). Images larger than 2048 px or 4.5 MB are scaled down in the browser
  first. Click a picture to open it full size. Editing a message keeps its images.
  The agent also sees images it opens with `Read` and those MCP tools return, such as
  screenshots (up to 5 MB and 8000 px a side). A model that can't see images goes on without
  them. A long chat keeps only the newest ones; the agent can open a file again.
- **Images out**: with image generation set up (*Settings → Images*), the **Image**
  button in the composer turns the next message into a prompt. The picture appears
  in the chat and is saved in `~/.noesys/webui/images/`. In Agent mode the agent
  also gets a `GenerateImage` tool that saves an image into the project, such as
  an icon or placeholder art; it asks first, like a file write.
- **Web search**: with a search service set up (*Settings → Web Search*), the agent and its
  sub-agents get a `WebSearch` tool: the title, address and a short text of the best results,
  which the agent can then open with `WebFetch`. It works with Brave Search and Tavily (with
  your key) or your own SearXNG server (its `settings.yml` must allow the `json` format), also
  in the terminal. It asks before each search, because the query goes to that service. To set it
  up without the page, see `[search]` under *Configure*.
- **Settings** (from the account button at the bottom of the sidebar), laid out like
  Open WebUI's, with a search box over the tabs:
  - *General*: theme (dark, OLED dark, light, system), notifications when a reply
    finishes in a background tab, a system prompt for every chat, **Advanced
    Parameters** (reasoning effort, seed, stop sequence, temperature, top K/P,
    min P, frequency/presence penalty, max tokens; each Default or Custom), and the
    default approval mode for agent chats.
  - *Interface*: chat bubble UI, widescreen, chat direction, UI scale, username
    instead of "You", prompt suggestions, token usage (header counts plus the
    reply's tokens-per-second line), title auto-generation,
    expanded details, auto-scroll, Enter or Ctrl+Enter to send.
  - *Connections*: OpenAI API and Anthropic API sections; turn each connection or a
    whole section on and off; add or configure one (URL with a verify button, key,
    name, type, model IDs; presets for OpenAI, Anthropic, OpenRouter, Groq, Ollama,
    llama.cpp, LM Studio). Turning off the connection your default model lives on
    moves the default (and task model) to one that is still on, so the app starts.
  - *Models*: default model, task model (titles, sub-agents, summaries), and a
    searchable list to hide models from the selector and set each one's context size.
  - *Images*: turn image generation on and pick an OpenAI-compatible connection,
    an image model (`gpt-image-1`, `dall-e-3`, or whatever your server offers),
    the size and the quality. It uses the `/images/generations` endpoint, so OpenAI,
    Azure OpenAI, LocalAI and Stable Diffusion servers with an OpenAI-compatible API
    all work. Claude reads images but does not create them.
  - *Web Search*: on or off, the service, its key or URL, how many results the agent gets,
    and **Test**, which makes one real search. Each service keeps its own key.
  - *Chats*: import and export all chats (one JSON file, including attached
    images; generated images stay in `~/.noesys/webui/images/`), archived chats,
    archive all, delete all. An imported chat asks at least as often as your default
    approval mode does; if its folder is missing or on a network share, it starts in
    the default folder.
  - *Spending*: what the model calls cost, and a monthly limit (see above).
  - *Account*: your name and avatar, the gateway endpoint, sign out (when a key is set).
  - *About*: version, file locations, keyboard shortcuts.

Advanced Parameters go to OpenAI-compatible servers as given. Anthropic connections
receive only reasoning effort, stop sequences and max tokens, because current Claude
models reject temperature, top_p and top_k.

Model and connection settings made in the UI are written to `~/.noesys/webui.toml`,
which sits above `~/.noesys/config.toml` and below a project's `.noesys/config.toml`
(turning off a connection from `config.toml` writes only `enabled = false` there).
Everything else from the Settings dialog is in `~/.noesys/webui/settings.json`. API
keys entered in the UI are stored in plain text on this computer; `api_key_env` in
`config.toml` keeps them out of files. A saved key is only used for the server it was
saved for: after changing a connection's address to another server you type it again.
Chats are saved in `~/.noesys/webui/chats/`.

The server listens on 127.0.0.1 by default and rejects requests whose `Host` is not
local (blocks DNS rebinding) and requests sent by pages of other sites. `NOESYS_HOME`
moves the data folder (`~/.noesys`) elsewhere. If you bind it to another interface, set
`serve.api_key`: the UI then asks for it once and every `/api` and `/v1` request
must carry it. Anyone who can reach the UI can run commands in Agent mode.

REPL commands: `/model`, `/models`, `/clear`, `/compact`, `/cost`, `/todos`,
`/permissions`, `/init`, `/sessions`, `/skills`, `/<skill> [args]`, `/memory`, `/remember`, `/mcp`, `/help`, `/exit`. End a line with `\` for
multi-line input; Ctrl+C interrupts a running turn.

### Tools

| Tool | What it does | Approval |
|---|---|---|
| Read | numbered lines, offset/limit; the text of PDF and Word files; shows the model PNG, JPEG, GIF and WebP images | only outside the workspace |
| Write / Edit | create, overwrite (after Read), exact-string replace (CRLF-aware) | yes (or `accept-edits`) |
| Glob / Grep / LS | `.gitignore`-aware search | only outside the workspace |
| Bash | PowerShell on Windows, bash (or sh) elsewhere; timeout, output capped | yes |
| WebFetch | GET + HTML to text; at most 5 MB, follows redirects only within the site | yes |
| PortScan | open TCP ports of a host, with banners | yes |
| WebAudit | headers, common files and simple injection checks of your own site | yes |
| WebSearch | title, URL and snippet of the best results (only when *Settings → Web Search* is on) | yes |
| TodoWrite | task list | no |
| Planner | looks up and changes your tasks and events (unless *Settings → Personalization* says otherwise) | no |
| Agent | sub-agent with its own context, returns a report | no (its tools still ask) |
| GenerateImage | image from a prompt, saved to a file (only when *Settings → Images* is on) | yes (or `accept-edits`) |

Allow-list rules skip the prompt: `allow = ["Bash(cargo *)", "Edit"]`; `deny` rules
always block.

- A `*` in a `Bash` allow rule stays within one command: `Bash(cargo *)` covers
  `cargo test`, but `cargo test; del x` (also `&`, `|`, `>`, `$(…)`, a second line)
  asks. `deny` rules look at every command of such a chain.
- Path rules (`Edit(src/*)`) match the path relative to the workspace or the whole
  path, after `..` and links are resolved, with `/` or `\`.
- The workspace is the chat's folder. File tools ask before touching anything
  outside it, also with `accept-edits`, unless a rule names that path; so do the
  folder with Noesys's own settings and keys, and edits to a project's
  `.noesys/config.toml`. Skills that are turned on can be read.
- *Always allow* counts for that one chat until Noesys restarts; for a path outside
  the workspace it covers that folder only.
- A shell command can reach any file, so `Bash` can't be held to the workspace: it
  asks every time unless a rule, *Always allow* or bypass mode covers it.

### Open WebUI + Noesys

Run `noesys serve`, then in Open WebUI: **Settings → Connections → OpenAI API**, URL
`http://127.0.0.1:4141/v1` (key = `serve.api_key` if you set one). Aliases and each
provider's `models` list show up as models; requests follow the same fallback chains.
The gateway serves chat (text, streaming, and images sent as `image_url` data URLs);
for tool use, use Noesys's own UI or REPL.

## Layout

```
src/
  main.rs            CLI
  config.rs          layered TOML config + sample
  router.rs          aliases, retries with backoff, fallback chains
  providers/         openai.rs, anthropic.rs (streaming SSE adapters)
  agent.rs           agent loop, system prompt, compaction, sub-agents
  tools/             fs.rs, shell.rs, web.rs, search.rs, net.rs, webaudit.rs, mod.rs (specs + dispatch)
  permissions.rs     ask / accept-edits / bypass + allow/deny rules
  changes.rs         copies of changed files, for Revert
  checkpoint.rs      finds what commands and MCP tools changed in a folder
  diff.rs            compares two versions of a file
  documents.rs       the text of PDF and Word files, read in a process apart
  folder_picker.rs   Windows' "choose a folder" window
  climb.rs           tries models from cheap to strong until the tests pass
  spending.rs        ledger of what model calls cost, and the monthly limit
  proof.rs           what shows that a reply's changes work
  repl.rs            interactive loop and slash commands
  server.rs          HTTP server, auth/host guard, OpenAI-compatible gateway
  webui.rs           web UI API: chats, streaming turns, approvals, connections
  webui/             index.html, app.js, planner/ (one file per view), their .css, icon.svg (embedded in the binary)
  session.rs         ~/.noesys/sessions persistence
tests/ui/            web UI tests (run with test-ui.ps1)
linux.ps1            the Linux packages, made on Windows (linux/ puts them together)
```

## License

[MIT](LICENSE)
