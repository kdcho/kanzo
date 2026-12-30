## 0.4.3+refinement.26

A project can have more folders than its workfolder, like the public copy of a private repo. Add them in Settings, under **Project workfolders**, each with a note that tells agents what it's for. Agents can read them in refinement and change them after it, and are told to ask before they push from one. The changed files and **Mark done** cover them too.

## 0.4.3+refinement.25

A chat whose task is done says so above the message box, in place of the review buttons, for as long as the task stays in `done`.

## 0.4.3+refinement.24

Choosing a workfolder in **New project** also links the repo of its git remote, so there's no repo to type. The repo box shows only without a workfolder, or when its repo can't be linked: it has no remote, or another project has it. A path that isn't a folder is refused right when you pick it.

## 0.4.3+refinement.23

**New project** can also set the project's workfolder on this computer: pick one of your git repos, or paste a folder's path. Leave it empty and Kanzo asks when an agent first needs it, as before.

## 0.4.3+refinement.22

**Mark done** no longer says that merged work isn't merged, or that the remote can't be reached, after a branch like `dev` was deleted there.

## 0.4.3+refinement.21

Links in the installed app open in your default browser, not in the browser the app runs in.

## 0.4.3+refinement.20

A chat whose task is in review shows the ways on from there, above the message box. **Request changes** moves the task back to `doing` with your next message, and the agent hands it back after. **Commit & open PR** asks the agent to do that and to put the link on the task. **Mark done** warns you first if there are uncommitted changes, or work that isn't merged yet.

## 0.4.3+refinement.19

The newest comment on a task is at the top. The box to write one is above the comments, with the agents at work right under it.

## 0.4.3+refinement.18

Refining a ticket with Gemini no longer activates `/plan` mode or silently rejects directory-listing commands (which cancelled the `agy acp` turn). Gemini now gets the repository's file index upfront for `read_file`, shows live **Allow** / **Deny** cards whenever a command needs approval, keeps ticket titles intact, and offers **Try again** on failed runs.

## 0.4.3+refinement.17

Projects in the sidebar list their ticket and repo chats underneath, named after the ticket. Clicking one opens a full chat view with model and execution mode pickers, live streaming, collapsible tool steps, and **Allow** / **Deny** prompts for both Claude and Gemini (via `agy acp --sandbox`). Default models, modes, and project workfolders live under **Settings → Agents**.

## 0.4.3+refinement.16

Gemini does the work on a task in the task too, with no terminal. It can't ask while it works, so it writes its questions in its comment and goes on when you answer. It only edits files until **Auto mode for Gemini** in Settings lets it run commands.

## 0.4.3+refinement.15

**Auto mode for Gemini** in Settings starts it in its own auto mode when it opens in a terminal. It's off until you turn it on: Gemini then hardly asks, also before it deletes.

## 0.4.3+refinement.14

A second notification about the same task pops up and sounds again, instead of replacing the first one in silence.

## 0.4.3+refinement.13

Claude works in its auto mode when it has no window: an automatic check decides what it may run, so it asks far less. It still asks before it pushes, deletes a folder or discards changes in git. **Auto mode for Claude** in Settings turns it off, for the questions as they were.

## 0.4.3+refinement.12

Claude reads the images attached to a task without asking. While it refined or answered, it couldn't read them at all. It is also told to edit files directly and to run short commands, so its questions are fewer and easier to read.

## 0.4.3+refinement.11

Claude no longer asks before it reads, edits or copies files in the repo with `sed` or `cp`. Outside the repo it still does.

## 0.4.3+refinement.10

Enter sends a comment, and Shift+Enter starts a new line. On a touch screen Enter stays a new line.

## 0.4.3+refinement.9

Claude does the work on a task without a terminal. It edits the repo and runs its tests and builds, and asks on the task before anything else, with **Allow**, **Always allow** and **Deny**. The task lists the files it changed, and a click compares one in VS Code. A mention on a task that is out of refinement can start work too. Gemini still works in a terminal, as it can't ask.

## 0.4.3+refinement.8

**Reply** on a comment quotes it, or the part selected in it, and mentions the agent that wrote it. A click on the quote goes to the comment. An agent has one name in the chat, with "in the terminal" on what it wrote there, and Kanzo now also continues a chat that Gemini began in a terminal.

## 0.4.3+refinement.7

A task's comments read as a chat: yours on the right, each agent on the left with its name and color, in larger text. Typing `@` suggests the agents, and the task's panel is wider.

## 0.4.3+refinement.6

A third theme, **Dark gray**, in Settings under Board: softer than Dark, which is black.

## 0.4.3+refinement.5

Dragging a card shows three places to drop it in `todo`: start the agent that last worked on it, start the other one, or only move it. An agent started on a task, from there or from **Hand to agent**, continues the chat it has on it, with a new chat as the other choice in the menu.

## 0.4.3+refinement.4

A comment of yours with `@claude` or `@gemini` asks that agent, which answers in a comment, with no window. It can read the project's repo and update the task, nothing else, and your next mention continues the same chat. Handing over a task in refinement works this way too. The task shows what the agent is doing, with **Stop**, and opens its chat in a terminal.

## 0.4.3+refinement.3

**Hand to agent** is on each card too, and asks which repo on this computer a project is, instead of needing it in `config.toml`.

## 0.4.3+refinement.2

On Windows and macOS, **Hand to agent** in a task's panel opens Claude or Gemini in a terminal on that task, in the folder `config.toml` sets for the project.

## 0.4.3+refinement.1

A local build of Kanzo, from the code after 0.4.3.

Turn on a Refinement column in Settings: agents take rough tasks there with `refine_task`, make them clear, and leave them for you to approve.

## 0.4.3

### New features

- Tasks have a priority, P0 to P3, that people set on the board and agents set over MCP, in place of tags like `P1` (thanks @tony199555). ([#88](https://github.com/emanuele-em/kanzo/pull/88))
- With Notifications on in Settings, this computer tells you when an agent escalates a task, like **api#12 needs you**, even with no board page open. ([#89](https://github.com/emanuele-em/kanzo/pull/89), [#92](https://github.com/emanuele-em/kanzo/pull/92))
- An agent can change a task's status and leave its handoff comment in one `update_task` call, and hands a task to you with `escalated: true` (thanks @matkarimov099). ([#58](https://github.com/emanuele-em/kanzo/pull/58))
- Agents can move a task to another project with `update_task` (thanks @81Vm3). ([#73](https://github.com/emanuele-em/kanzo/pull/73))
- A computer that joined a shared board shows both boards in its sidebar, and its own board keeps working while the shared one is off. ([#75](https://github.com/emanuele-em/kanzo/pull/75))
- `GET /api/events` reports board changes as they happen, so a service can follow the board, like starting an agent when a task lands in a column (thanks @yedoma-labs-developer, and @luislobo14rap for the idea). ([#80](https://github.com/emanuele-em/kanzo/pull/80))
- A `hosts` setting in `config.toml` lets the board run behind a reverse proxy like `tailscale serve` or Caddy (thanks @guusvw). ([#71](https://github.com/emanuele-em/kanzo/pull/71))
- Settings → Board picks a light, dark or system theme (thanks @ayarulin). ([#60](https://github.com/emanuele-em/kanzo/pull/60))
- A task's project is picked from the board's own menu, with each project's color, in place of the system's list (thanks @81Vm3). ([#74](https://github.com/emanuele-em/kanzo/pull/74))
- The board works in a sandboxed frame, like Hermes Desktop's plugin pages: it asks you to confirm in the page itself, not in a browser dialog (thanks @0sahil). ([#70](https://github.com/emanuele-em/kanzo/pull/70))
- A Kanzo installed with Homebrew leaves updating to `brew upgrade kanzo`, and says a new version is out only once Homebrew has it. ([#91](https://github.com/emanuele-em/kanzo/pull/91))

### Bug fixes

- Fixed the x64 Linux release crashing with "Illegal instruction" on CPUs without AVX2, like the Celeron J3355 (thanks @ytellaa and @VoxMachina1). ([#68](https://github.com/emanuele-em/kanzo/pull/68))
- Each release now runs the x64 Linux program on an emulated CPU without AVX before it's published, to catch that crash (thanks @compiler-segfault). ([#87](https://github.com/emanuele-em/kanzo/pull/87))
- Fixed repo links always going to GitHub, even for a project linked to a GitLab repo (thanks @thfaix). ([#85](https://github.com/emanuele-em/kanzo/pull/85))
- Fixed the board not loading at all on Safari 13.1, Chrome 80 and Firefox 78 since 0.4.1. ([#90](https://github.com/emanuele-em/kanzo/pull/90))

### Docs

- The README is now in Turkish too (thanks @lprvy). ([#69](https://github.com/emanuele-em/kanzo/pull/69))
- The README is now in Japanese too (thanks @eltociear). ([#79](https://github.com/emanuele-em/kanzo/pull/79))
- The README pictures show the shared board's sidebar, in the style of kanzo.space. ([#77](https://github.com/emanuele-em/kanzo/pull/77), [e553bca](https://github.com/emanuele-em/kanzo/commit/e553bca))

### Dependencies

- Updated rmcp to 3.11.0, rusqlite to 0.43.0, clap to 4.6.9 and toml to 1.2.1. ([#65](https://github.com/emanuele-em/kanzo/pull/65), [#83](https://github.com/emanuele-em/kanzo/pull/83))
