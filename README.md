<p align="center"><img src="assets/noesys-256.png" width="96" alt=""></p>
<h1 align="center">Noesys</h1>
<p align="center">A coding agent for Windows and Linux that works with the AI models you choose.</p>
<p align="center">
  <a href="#install">Install</a> ·
  <a href="#first-steps">First steps</a> ·
  <a href="#what-it-can-do">What it can do</a> ·
  <a href="#in-the-terminal">Terminal</a> ·
  <a href="#settings-file">Settings file</a> ·
  <a href="#tools-and-approvals">Tools</a> ·
  <a href="#your-data-and-safety">Your data</a> ·
  <a href="#build-it-yourself">Build</a>
</p>

Give Noesys a folder and a task. It reads the code, edits files and runs commands there, and it asks before it changes files or runs most commands. After a change it shows which tests really ran, so you don't have to take the model's word for it.

<p align="center"><img src="assets/screenshot.png" width="900" alt="A chat in Noesys: the agent fixed a bug and added a test. A card below says: Proven, the tests fail without this change and pass with it."></p>

- **Any model.** Anthropic, OpenAI, OpenRouter, Groq, or a model on your own computer through Ollama, LM Studio or llama.cpp.
- **A team of agents.** Cheap or free models do the work they are good enough for. When one is out of credit or at its limit, the next one goes on, so the work doesn't stop.
- **No account.** Chats, settings and keys are saved on your computer. What you write and what the agent reads go to the model provider you choose.
- **Three ways to use it.** An app, an agent for the terminal and an OpenAI-compatible API, all in one program.

## Install

Download the file for your system from the [latest release](https://github.com/NakajimaaSouta/Noesys/releases/latest). All of them are for 64-bit PCs (x86-64).

| Your system | File |
|---|---|
| Windows 10 or 11 | `Noesys-…-Setup.exe` |
| Ubuntu, Debian, Linux Mint | `noesys_…_amd64.deb` |
| Any other Linux | `Noesys-…-x86_64.AppImage` |

### Windows

Run the setup. It needs no administrator rights. It isn't signed yet, so Windows may warn you about an unknown app: choose **More info**, then **Run anyway**.

Noesys shows its window with Microsoft's WebView2 Runtime. Windows 11 already has it. If it's missing on your computer, the setup tells you.

### Linux

- **`.deb`:** open it with your software center, or run `sudo apt install ./noesys_*_amd64.deb` in the folder it is in. Noesys is then in your applications menu.
- **`.AppImage`:** one file that needs no installation. Allow it to run (in the file's properties, or with `chmod +x`), then double-click it. If nothing opens, start it in a terminal to see why. Usually FUSE is missing, which is in the `fuse3` package.

On Linux, Noesys opens in your browser and keeps running when you close the tab. To end it, click your name at the bottom left and choose **Quit Noesys**.

Four things exist only on Windows so far: a window of its own, the [browser](#browser) in it, the folder picker (on Linux you type the path) and the schedule's reminders.

### Updates

Noesys doesn't look for updates by itself. To update, quit it and install the new version over the old one, or replace the AppImage. Your chats and settings stay. What is new in each version is on the [releases page](https://github.com/NakajimaaSouta/Noesys/releases).

## First steps

1. **Connect a model.** Click your name at the bottom left, then **Settings → Connections**. Click the gear next to Anthropic, OpenAI or OpenRouter and enter your API key. **+** adds any other OpenAI-compatible server, such as Groq or LM Studio.
2. **Choose the model** at the top of the page.
3. **Choose your project's folder** below the message box.
4. **Write what you want**, for example: *Run the tests and fix what fails.*

**So that the work goes on when your model is out of credit or at its limit,** add a backup from another provider: open the side panel (top right), then **Agents → Backup models**.

For models on your own computer, Ollama works without a key as soon as it runs. llama.cpp is expected on port 18881; change the address if yours uses another. Many small models write their tool calls into the text of the answer. Noesys recognizes the usual forms and runs them.

Next to the folder you choose when the agent has to ask you:

| | Changing files | Commands and network |
|---|---|---|
| **Plan first** | never | only reads web pages, after asking |
| **Ask before changes** (default) | asks | asks |
| **Auto-accept edits** | doesn't ask | asks |
| **Never ask** (only for a sandbox) | doesn't ask | doesn't ask |

With **Plan first** the agent only reads your project and answers with a plan. When you like it, click **Carry out the plan** below it.

## What it can do

### Chat and Code

The switch at the top of the sidebar divides Noesys in two. Each side has its own list of chats, its own start page and remembers its own model.

- **Chat** is for conversations. It can't touch your files or run commands.
- **Code** is the agent that works in your folder.

The switch brings you back to the chat you had open on the other side. The search finds chats on both, and **Move to Code** or **Move to Chat** in a chat's ⋯ menu gives it to the other side. In the Windows app, Ctrl+1 and Ctrl+2 switch too. Projects and the schedule are shared.

In **Code**, each step is a line you can open, and edits are shown as a diff. Longer jobs get a task list, and pieces of the work can go to [agents](#agents).

- Write while a reply is running: the agent reads it before its next step. Esc stops the reply.
- If Noesys is closed or the computer stops in the middle of a reply, the chat still has everything up to the last step, and you can tell the agent to go on.
- Every folder is a project. The sidebar lists its chats below it: **+** starts another one there, and its ⋯ menu leads to the project's page and to [several sessions at once](#several-sessions-at-once). The card above switches to another project or opens a new folder. New chats stay in the folder you are in.
- When a decision is yours, the agent asks with answers to click. You can also write your own, or **Skip** and let it decide.
- Deleted projects go to the trash with their chats. **Projects → Trash** restores them or deletes them for good. Your files in the folder are never touched.
- Type `@` in the message box to name a file or folder of your project. The agent looks at it first.
- After every edit, Noesys checks JSON, TOML, JavaScript and Python files for syntax errors and tells the model at once when it broke one. JavaScript needs Node, Python needs Python.
- Servers, watchers and long builds can run in the background while the agent works on. A command that takes longer than expected goes on there, too, instead of being stopped. The side panel lists them, with their output and a **Stop**. They run on after the reply, and end when you delete the chat or close Noesys.
- Small models often get details wrong. Noesys corrects a tool call that is almost right, such as another name for a field, a different indentation in an edit, or `&&` in Windows PowerShell. When a model goes in circles or stops before the work is done, Noesys tells it so, and you see a note in the reply.
- Edit an earlier message, regenerate a reply, or choose **Branch from here** to try another direction in a new chat.
- In a reply, the steps between two pieces of text are one line, such as *Edited index.html, ran 2 commands*. Click it to see each of them. To see all at once, turn on **Settings → Interface → Expand details by default**.
- The side panel (top right) also shows the Git branch, the agents and their models, how full the model's context is, and what the chat changed, to [review and commit](#review-and-commit).
- Put instructions for a project in a file named `NOESYS.md` in its folder. `AGENTS.md` and `CLAUDE.md` work too. `~/.noesys/NOESYS.md` counts for every project.

### Several sessions at once

One project, up to six chats that work on it at the same time: one on the user interface, one on the server, one that only tests. In **Code**, open the ⋯ menu of a folder in the sidebar and choose **Multi-session workspace**. It is on the project's page, too.

<p align="center"><img src="assets/sessions.png" width="900" alt="Three sessions of one project side by side: Main has a plan, Frontend is writing, Backend is done. The dock below also shows Testing, which waits for permission, and Research. The side panel lists what each session did."></p>

- Each session is a chat of its own, with its own history, model, folder and permissions. All of them work at the same time, also the ones whose window is minimized.
- The windows arrange themselves by how many are open. Drag the bars between them, drag a title onto another window to swap the two, or maximize one. The dock below shows what each session does and whether it waits for you, is done or failed.
- When a session is done that you are not looking at, you hear a sound and see a notice. The loudspeaker at the top turns the sound off.
- Sessions don't see each other's chats. Noesys tells them in short notes what the others work on, which files they changed and what they decided. **Activity** in the side panel shows all of it, also what each session was told, and there you can write to all of them.
- A session that is about to change a file that another one changed since it last read it is stopped and has to read it again first. **Files** in the side panel shows who changed what.
- Closing a session keeps its chat, and a chat you already have can be opened as a session.

<details>
<summary>Keys</summary>

| | |
|---|---|
| Alt+1 to Alt+6 | go to a session |
| Alt+N | new session |
| Alt+Up, Alt+Down | maximize, minimize |
| Ctrl+Shift+E | side panel |

</details>

### Browser

The app for Windows has a browser beside the chat. The compass at the top right opens it, or Ctrl+Shift+B. It shows pages with WebView2, the engine of Microsoft Edge.

- It has tabs, bookmarks, a history, downloads, zoom, search on the page and developer tools. The tabs of the last time are there again at the next start.
- Links in chats open in it. With Shift, a link opens in your own browser.
- The paper clip next to the address adds the text of the page, or a picture of what you see, to your message. A right click on a page does that too, also with only what you selected.
- The agent can use it: it opens the page it is working on, clicks, types, and reads what changed and what the console says. You can watch it, and it asks you before it opens or does something.
- It works in tabs of its own, where it isn't signed in as you. If you want help with the page you have open, say so. It then asks for that tab, and may use it only on that site until you take it back.
- It can't open Noesys itself or files outside the folder, and it doesn't download anything. When a page asks for a file, you choose it.
- What you type goes to the search engine only when you press Enter.

**Settings → Browser** changes the search engine and where links open, deletes the history and cookies, and turns the browser off for the agent.

<details>
<summary>Keys</summary>

| | |
|---|---|
| Ctrl+Shift+B | open or close the browser |
| Ctrl+T | new tab |
| Ctrl+L | address |

These work in the browser:

| | |
|---|---|
| Ctrl+W, Ctrl+Shift+T | close the tab, open it again |
| Ctrl+Tab, Ctrl+1 to Ctrl+9 | go to another tab |
| Alt+Left, Alt+Right, F5 | back, forward, reload |
| Ctrl+F, Ctrl+P | search on the page, print |
| Ctrl+D, Ctrl+H, Ctrl+J | bookmark, history, downloads |
| Ctrl+Plus, Ctrl+Minus, Ctrl+0 | zoom |
| F12 | developer tools |

</details>

### Terminal in the app

The button with the prompt at the top right opens a terminal below the chat, in the folder you work in. So does Ctrl+`.

- It is a real shell: PowerShell, Command Prompt or Git Bash on Windows, and your own shell on Linux. Programs that fill the screen work too, such as vim or less.
- Every terminal has a tab. What runs in it goes on when you close the panel or reload the page. It ends when you close the tab or quit Noesys.
- A click on a web address opens it. Ctrl+C copies what is selected. When nothing is selected, it stops the program.
- The paper clip adds what you selected, or the last 200 lines, to your message.
- The agent can read it, for example when you ask why your server stopped. It asks you first, because it sees everything that is shown there. It can't type there: its own commands run apart from your terminals.

<details>
<summary>Keys</summary>

| | |
|---|---|
| Ctrl+` | go to the terminal, or close it when you are in it |
| Ctrl+Shift+` | one more terminal |
| Ctrl+Shift+C, Ctrl+V | copy, paste |
| Shift+Page Up, Shift+Page Down | scroll |

In the terminal, Ctrl with a letter belongs to the shell, and Ctrl+Shift with a letter to Noesys.

</details>

### Proof

A reply that changed code ends with a card. Noesys writes it from what it saw, not from what the model says:

- the tests, builds and linters that really ran, their results, and whether files changed after that;
- a warning when tests were removed, skipped or had their checks changed;
- a warning when the reply claims a success that nothing shows (in English only). The model first gets one chance to check it.

**Prove it** goes further. Noesys copies the folder and runs the tests twice, once with the change and once without it. Tests that fail only without the change prove that it works. Tests that pass both times say nothing about it.

<details>
<summary>Good to know about <b>Prove it</b></summary>

- Your files are only read, but the tests run for real. A database they use is your usual one.
- The copy can be up to 500 MB. It links `node_modules` and `.venv`, and leaves out `.git` and build caches.
- If a linked package leads back to your folder, the result can be unclear, because the tests may have run the changed code.
- Keep tests in files of their own, or for Rust in a `#[cfg(test)]` module at the end of the file.

</details>

### Review and commit

**Review**, under a reply and in the side panel, shows everything the chat changed that you haven't accepted yet, file by file and part by part. For each part:

- **Undo** puts the lines from before back on disk. The model is told, so it doesn't build on them.
- **Keep** accepts the part, and it is not shown again.
- **Take back** cancels the last step in a file.

In a Git repository you can then tick files, write a message and commit them to the current branch. Only the ticked files are committed, each as it is on disk; what else you changed or staged stays as it is. Your Git hooks run, and Noesys never pushes. What the agent commits itself counts as accepted.

Review shows what is on disk now, so lines that you or another chat changed in the same file are in it too.

### Revert

A reply lists the files it changed, also those that commands and MCP tools changed. **Revert** first shows what happens to each file, then puts them back. **Undo revert** brings the changes back. A file that changed again since then stays as it is, so revert the latest reply first.

<details>
<summary>What <b>Revert</b> can't bring back</summary>

Noesys keeps the copies for 30 days. They always cover the agent's own edits. To see what a command or an MCP tool changed, Noesys compares the chat's folder before and after. That leaves out:

- files outside the chat's folder, files that Git ignores, `node_modules`, `venv` and caches;
- Git itself, so a commit or a switched branch stays;
- files over 10 MB, what goes beyond 300 MB in all, and folders with more than 30,000 files (Noesys says so when it matters);
- what a program in the background writes after its command or the reply has ended.

If you save a file in the folder while a command runs, it counts as the reply's change. What other chats change is told apart. Only when two of them run commands in one folder at the same time can't Noesys always say whose change it is: such a file is marked as shared, and **Revert** leaves it alone.

</details>

### Agents

The main model can hand pieces of the work to agents. Each has a job, its own tools and its own models, so a cheap or free model does what it is good enough for. They work one after another.

| Agent | Its job | It may |
|---|---|---|
| `explorer` | finds its way in the project | only read |
| `researcher` | looks things up on the web | only read |
| `helper` | anything else that can be done on its own, such as running commands | do everything |
| `builder` * | writes code, one change at a time, with its tests | do everything |
| `reviewer` * | checks finished work for mistakes | read and run commands |
| `advisor` * | thinks hard problems through | only read |

\* Off until you turn it on or give it a model.

Open **Agents** in the side panel:

- Turn agents on and off, or add your own with **New agent**.
- Click an agent to list its models. The first one does the work; the others stand in for it. Without any it uses the task model (**Settings → Models**).
- **Answers this chat** lets you choose an agent yourself: it answers instead of the main model, with its own models and tools.
- **Backup models** go on with any chat.

A cheap way to start: a strong model for the chat, a free one for `explorer` and `helper`, and a cheap one that is good at code for `builder`. Give each a second model from another provider.

When a model is at its limit, out of credit or can't be reached, the work doesn't stop: the next model in line goes on from the same point, and what was done so far stays. Noesys leaves the empty one alone until its limit is over, or tries it again after a few minutes. The panel shows which model is in use and why; after topping up, click **Try again now**. If nobody is left, Noesys waits for a limit that ends within two minutes, and otherwise tells you what each service said.

### Climb

Climb starts with a cheap model and pays for a stronger one only when the tests fail. List your models from cheap to strong in **Settings → Models → Climb**, then choose **Climb** as the model.

- After code changes, the tests decide. If the model didn't run them, Noesys does, with the project's usual command: `cargo test`, `npm test`, `go test ./...` or `python -m pytest`.
- When they fail, the files are put back and the next model starts over, told what failed. The last model's work stays, whatever the tests say.
- The reply says which models tried and roughly what they cost.

Without tests, and for questions, the first model's answer stands. If a project's tests already fail before the change, every code change goes up to the last model.

### Spending

**Settings → Spending** estimates what your model calls cost, by day and by model. You can set a monthly limit that warns you or stops new messages.

Noesys knows the list prices of Claude models, and models on your own computer are free. For other models, enter the price yourself: calls without a known price are not in the total and don't count towards the limit.

### Schedule

Tasks and events that you and the model can both edit, as a day, a list, a board or a calendar. Ask in any chat: *what's on tomorrow?* or *add a task to pay the rent by Friday*.

On Windows, a notification comes 15 minutes before something with a time, and one at 9:00 about the day, as long as Noesys is open. The model only sees what it looks up. You can make the schedule read-only for it, or turn it off, in **Settings → Personalization**.

Tasks and events can repeat: every day, Monday to Friday, every week, every 2 weeks, every month or every year, with an end if you like. A task that is done goes to its next date. Click a day of a repeating event to skip only that day; every other change counts for all its days.

### And also

- **Projects:** chats that share instructions, files and a folder. In Code each folder is one by itself. Its chats can [work at the same time](#several-sessions-at-once).
- **Memory:** say *remember that…* and Noesys knows it in every chat. You can see, change and delete all of it in **Settings → Personalization**.
- **Skills:** instructions for one kind of task, in a `SKILL.md`. Type `/` to run one. Noesys also loads the skills in `~/.claude/skills`, and those in a project's `.noesys/skills` or `.claude/skills`.
- **MCP servers:** local ones (stdio) and remote ones (Streamable HTTP). **Settings → MCP** also takes the `mcpServers` JSON you would paste into Claude Desktop or Cursor.
- **PDF and Word files:** Noesys reads the text of `.pdf` and `.docx` files up to 20 MB. It can't read scans.
- **Images:** attach up to 10 per message for models that can see. With an image model set up, Noesys can also make them.
- **Web search:** with Brave Search, Tavily or your own SearXNG server.
- **Backup:** chats, projects, settings and more in one `.zip`, in **Settings → Account**. API keys are only in it if you say so.

## In the terminal

```sh
noesys                                  # the agent, in the folder you are in
noesys -C path/to/project               # in another folder
noesys -m local                         # with another model or alias
noesys -c                               # go on with the last conversation in this folder
noesys -p "why does the build fail?"    # one question, one answer
noesys --permission-mode accept-edits   # ask only before commands and network access
noesys models                           # your connections and their models
noesys app                              # opens the app
noesys serve                            # web UI and API on http://127.0.0.1:4141
```

The terminal uses the same connections as the app. Type `/help` to see the commands; `/agent` lists the agents and lets one of them answer, `/permissions plan` lets it only read and write a plan (then `/permissions ask` and a message like *go* start the work), and `/background` lists the commands in the background and stops them. Ctrl+C interrupts a reply, and `\` at the end of a line lets you go on in the next one.

- With `-p` Noesys can't ask you anything. What needs your approval is refused, unless a rule or `--permission-mode` allows it.
- Proof, Review, Revert, moving up in Climb and several sessions at once are only in the app.
- The AppImage takes the same options: `./Noesys-*.AppImage -C ~/project`. Without any, it opens the app.

**On Windows**, the setup doesn't add `noesys` to your `PATH`. In PowerShell, start it like this:

```powershell
& "$env:LOCALAPPDATA\Programs\Noesys\noesys.exe"
```

To type just `noesys`, search for **Edit environment variables for your account** in the Start menu and add `%LOCALAPPDATA%\Programs\Noesys` to `Path`.

## Settings file

Most settings are in the app. For the rest, `noesys init` writes `~/.noesys/config.toml` (`~` is your home folder, on Windows `%USERPROFILE%`). An example:

```toml
model = "anthropic/claude-opus-5-5"         # connection/model, or an alias
fast_model = "anthropic/claude-haiku-5-5"   # for summaries, titles and agents without a model of their own
backup_models = ["openrouter/some-model"]   # go on when a chat's model has nothing left
trusted_folders = ["C:/work/my-project"]    # see "A project's own settings" below

[aliases]
local = "llamacpp/default"

[fallbacks]   # tried in this order when a model can't be reached
"anthropic/claude-opus-5-5" = ["openrouter/anthropic/claude-opus-5.5", "local"]

[agents.builder]   # a built-in agent, or a name of your own with a `description`
models = ["deepseek/deepseek-chat", "sonnet"]   # the first does the work, the others stand in
# instructions = "Write tests first."
# tools = "all"   # or "read", or "run": read, and run commands

[climb]   # from cheap to strong
models = ["haiku", "sonnet", "opus"]

[context_windows]   # in tokens, for models that don't have 180000
"llamacpp/default" = 32768

[prices."groq/some-model"]   # dollars per million tokens
input = 0.5
output = 0.8

[providers.groq]
kind = "openai"   # or "anthropic"
base_url = "https://api.groq.com/openai/v1"
api_key_env = "GROQ_API_KEY"   # the environment variable that holds the key

[permissions]
mode = "ask"   # plan | ask | accept-edits | bypass
allow = ["Bash(git status*)", "Bash(cargo *)"]
deny = ["Bash(git push*)"]

[search]
enabled = true
provider = "brave"   # brave | tavily | searxng

[search.brave]
api_key_env = "BRAVE_API_KEY"

[serve]
port = 4141
# api_key = "..."   # see "Your data and safety"
```

**Context size.** When a conversation fills 85% of the model's context, Noesys first shortens the older results of tools. If that doesn't free enough, it replaces the conversation with a summary, which keeps your last request, the task list and the names of the changed files as they are. **Compact** in the chat's ⋯ menu does that right away; it can't be undone. For local models, set the size your server was started with, here or in **Settings → Models**. The agent needs about 16,000 tokens or more.

**A project's own settings.** A project can have its own `.noesys/config.toml`. Projects come from other people too, so it can only set models, aliases, fallbacks, Climb, sizes and limits, and add `deny` rules. Everything else in it is ignored, unless the folder is in your `trusted_folders`.

<details>
<summary>All options of a connection</summary>

| Option | |
|---|---|
| `kind` | `openai` or `anthropic` |
| `base_url` | the server's address |
| `api_key_env`, `api_key` | the environment variable with the key, or the key itself |
| `enabled` | `false` turns the connection off |
| `models` | the models offered through the API |
| `headers` | sent with every request |
| `extra_body` | added to every request |
| `max_tokens_field` | for servers that call it something else, such as `max_completion_tokens` |
| `timeout_secs` | the longest silence before Noesys gives up (600) |
| `thinking`, `effort`, `api_version`, `server_fallbacks` | only for `anthropic` |

An `[env]` section sets environment variables for the agent's commands.

</details>

<details>
<summary>Anthropic models</summary>

Requests are marked for prompt caching, so long chats pay the lower cache price for what the model has read before. Of the Advanced Parameters, only reasoning effort, stop sequences and max tokens are sent, because current Claude models reject the others.

</details>

## Tools and approvals

| Tool | What it does | Asks first |
|---|---|---|
| Read | opens files, also images and the text of PDF and Word files | only outside the folder |
| Glob, Grep, LS | find files and search in them | only outside the folder |
| Write, Edit | create and change files | yes, unless edits are auto-accepted |
| GenerateImage | makes an image file, when **Settings → Images** is on | like Write |
| Bash | runs a command: PowerShell on Windows, bash or sh on Linux; also in the background, where it goes on when it takes long | yes |
| BashOutput | reads what a command in the background prints, or stops it | no |
| WebFetch, WebSearch | read a web page; search the web, when that is set up | yes |
| BrowserOpen, BrowserAct | open a page in the [browser](#browser); click and type on it | yes |
| BrowserTab | uses the tab you have open | yes |
| TerminalRead | reads your terminal in the app | yes |
| BrowserRead | reads the page in its tab, also as a picture, and the console | no |
| PortScan, WebAudit | look for open ports and simple security problems; only for systems you may test | yes |
| MCP tools | whatever the server offers | yes, unless marked read-only |
| Agent | hands a piece of the work to an agent | no, but its tools do |
| AskUser | a question to you, with answers to choose from | no |
| TodoWrite, Memory, Planner, Skill | the task list, memories, schedule and skills | no |
| Sessions | what the other [sessions](#several-sessions-at-once) of a project do, and notes to them; it can't give them tasks | no |

Rules in the settings file change that. `allow` skips the question; `deny` always blocks, also with *Never ask*.

- `"Edit"` is a whole tool, `"Bash(cargo *)"` a pattern.
- For a chain such as `cd web && cargo test 2>&1 | tail -20`, each command needs an `allow` rule of its own. `cargo test; del x` asks, although `Bash(cargo *)` is allowed, and so do `>`, `&`, `$(…)` and anything hard to read. No rule is needed for `cd`, `ls` and `pwd` inside the folder, for `echo` between other commands, and for what only shortens their output (`tail`, `Select-Object -Last 20`, `grep` after a `|`). `deny` rules look at every command in a chain.
- Rules with a path, such as `Edit(src/*)`, fit the path inside the folder or the whole path, with `/` or `\`.
- **Always allow** in a question counts for that chat until Noesys restarts. In the browser it counts for one site.
- For the browser's tools a rule can name addresses: `"BrowserOpen(http://localhost:*)"`.
- For files outside the folder and for Noesys's own settings the agent asks also with *Auto-accept edits*, unless a rule names them. A command can reach any file, though, so `Bash` can't be kept inside the folder.

## Your data and safety

Everything is in `~/.noesys`. The environment variable `NOESYS_HOME` moves it somewhere else.

| In `~/.noesys` | |
|---|---|
| `config.toml` | your settings file |
| `webui.toml` | connections and models from the app, with API keys as plain text |
| `webui/` | chats, images, projects and the app's settings |
| `sessions/` | conversations in the terminal |
| `planner/`, `memory.json`, `skills/`, `mcp.json` | schedule, memories, skills and MCP servers |
| `browser/` | bookmarks and history of the browser |
| `desktop/` | the app's window, and the browser's tabs, cookies and cache |
| `usage/` | what each model call cost, without any text from your chats |
| `changes/`, `checkpoints/` | copies of files for Review and Revert |
| `backups/` | your data as it was before you restored a backup |

- To keep an API key out of files, put it in an environment variable. Noesys knows `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENROUTER_API_KEY`; for others, use `api_key_env`. On Linux it also finds those that `~/.bashrc` sets.
- Noesys only listens on your own computer (`127.0.0.1`) and refuses requests from the pages of other websites.
- **Whoever can open the web UI can run commands as you.** Set `api_key` under `[serve]` if other people log in to the same computer, or if you open it to your network with `noesys serve --host`.
- This is an early version. Keep your work in Git, and read what the agent asks before you allow it.

## Use it from other programs

While `noesys serve` runs, `http://127.0.0.1:4141/v1` is an OpenAI-compatible API with your connections, aliases and fallbacks. In Open WebUI, add it under **Settings → Connections → OpenAI API**. The key is the `api_key` from `[serve]`, if you set one.

It answers with text, also streamed, and takes images as `data:` addresses. It has no tool calls.

## Build it yourself

### Windows

1. Install [Rust](https://rustup.rs). It offers to install Visual Studio too, which you can skip. Then run `rustup default stable-x86_64-pc-windows-gnu`.
2. Download MinGW-w64 from [WinLibs](https://winlibs.com) and unpack it so that `%USERPROFILE%\winlibs\mingw64\bin` exists.
3. In the project's folder:

```powershell
.\build.ps1 -Release                   # the program, in bin
.\build.ps1 -Test                      # unit tests and a debug build
winget install JRSoftware.InnoSetup    # needed once for the next line
.\installer.ps1                        # the setup for Windows, in dist
.\linux.ps1                            # the .deb and the AppImage, in dist
```

`.\bin\noesys.exe app` opens the app you built. The first run of `linux.ps1` downloads about 55 MB.

If Windows blocks scripts, start them like this: `powershell -ExecutionPolicy Bypass -File .\build.ps1 -Release`

It also works without MinGW if you have Visual Studio's Build Tools: keep Rust's default toolchain and run `cargo build --release`. The program is then in `target\release`.

### Linux

Take Rust from [rustup](https://rustup.rs), because the one from your distribution may be too old. You also need a C compiler, `pkg-config` and OpenSSL's headers. On Ubuntu and Debian:

```sh
sudo apt install build-essential pkg-config libssl-dev
cargo build --release    # the program: target/release/noesys
cargo test               # unit tests
```

### Tests of the web UI

They click through the real page in a browser you don't see, with a pretend model and a temporary data folder. Your chats, settings and keys are not used. You need Node.js 22 or newer, and Chrome, Chromium or Edge (`NOESYS_TEST_BROWSER` can name another one).

```powershell
.\test-ui.ps1                    # all tests
.\test-ui.ps1 -Only approval     # only tests with "approval" in their name
```

On Linux: `cargo build`, then `node tests/ui/run.mjs target/debug/noesys`

### Where things are

```
src/
  main.rs, repl.rs            command line and terminal
  agent.rs, tools/            what the agent does, and its tools
  notes.rs                    what it is told when it goes in circles or stops too early
  permissions.rs              when it asks
  router.rs, providers/       aliases, retries and fallbacks; Anthropic and OpenAI
  team.rs, rests.rs           the agents; models that have nothing left for now
  proof.rs, climb.rs          Proof and Climb
  changes.rs, checkpoint.rs   Revert
  changes/review.rs, git.rs   Review and commit
  journal.rs                  which chat changed which file, when several work in one folder
  activity.rs                 what the sessions of a project know of each other
  spending.rs                 what model calls cost
  server.rs, webui.rs         web server, API and what the page calls
  webui/                      the page: plain JavaScript and CSS, no build step
  webui/workspace/            its windows, dock and side panel for several sessions
  desktop.rs                  the app's window
  browser.rs, browser/        the browser in it, and the agent's tools for it
  webui/browser/              what the page shows around a web page: tabs, address, history
  terminal.rs, terminal/      your terminals in the app: the shells, and what is on their screens
  webui/terminal/             the panel that draws them, and its keys
installer/                    the setup for Windows
linux/                        puts the .deb and the AppImage together
tests/ui/                     tests of the web UI
```

## Background

Noesys began with reading the source of Open WebUI Desktop 0.1.4, and its web UI follows the style of Open WebUI. Nothing is copied from Open WebUI's AGPL code. Noesys is a new implementation in Rust.

It used to be called Lumen. The Windows setup removes Lumen 0.1.9 and keeps your data. Uninstall an older one yourself, and keep the data if it asks. At its first start, Noesys renames `~/.lumen` to `~/.noesys`. Lumen's backups, `LUMEN.md` files, a project's `.lumen` folder and `LUMEN_HOME` still work.

## License

[MIT](LICENSE)
