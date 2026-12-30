# agentdash

A live map of your [Claude Code](https://code.claude.com/docs) agents, in the terminal.

Claude Code is a conversation, and a conversation is one column of text. The work is not: one
agent reads files, another runs the tests, a third has been waiting four minutes for you to
say yes. agentdash shows all of it at once, and lets you step in.

![A short recording: one agent becomes nine, then a chat, a command, going back in time and usage](docs/demo.gif)

- [A tour](#a-tour)
- [Install](#install)
- [Keys](#keys)
- [With and without Rex](#with-and-without-rex)
- [Settings](#settings)
- [Your data](#your-data)

## A tour

All sessions in the recording and the pictures are made up.

### One agent

The main agent is in the middle, with the tools it can use around it: files, web, search,
tests, shell, git. A line lights up when it uses one, and it says in plain words what it is
doing. The line under the map says what everything is waiting for.

![A single agent running tests](docs/screens/one.png)

### Many agents in parallel

Subagents appear around the main agent, up to 24 with their names and 56 in all. They leave a
few seconds after they finish, so there is room for new ones.

![20 agents working in parallel on the map](docs/screens/many.png)

The timeline shows the ones at work, and `T` makes it bigger and brings the finished ones back.

![The bigger timeline with 20 agents](docs/screens/timeline.png)

### Point at anything

Point at an agent or a tool to see what it is, who is using it and for how long. The rest of
the map steps back.

![Details of the running tests](docs/screens/hover.png)

Click a tool for everything it was used for, such as every file that was read or changed.
Click an entry to go to that moment.

![Every file the agents touched](docs/screens/tool.png)

### Go back in time

Drag the timeline or press `←`, and the map shows that moment. `r` replays your last request.

![The map as it was 30 seconds ago](docs/screens/replay.png)

### Talk to an agent

Click an agent to read its conversation and send it a message, subagents included.

![An agent's conversation next to the map](docs/screens/chat.png)

### Claude Code, without leaving agentdash

Type `/` for Claude Code's own commands. The list comes from the version you have installed, so
it changes when Claude Code does. This part needs the [Rex](#with-and-without-rex) terminal.

![The menu with Claude Code's commands](docs/screens/commands.png)

A command that opens something, like `/model`, opens it right here.

![Claude Code's model picker inside agentdash](docs/screens/model.png)

When an agent needs your permission, the map turns yellow and the bell rings. `a` lets you
answer on the spot.

![Answering a permission question inside agentdash](docs/screens/question.png)

### Usage

What is left of your plan, whether your pace will last until it starts over, which sessions and
requests used the most, and what Claude Code suggests to use less.

![Plan limits, pace, and what used the most](docs/screens/usage.png)

### List and stream

The same agents as a list, with the conversation beside it. `i` shows exact tokens, ids and the
command to resume a session.

![All sessions and agents as a list](docs/screens/list.png)

Everything that happens in every session, line by line.

![The stream of events](docs/screens/stream.png)

### Nothing running

![The first screen, before any agent has started](docs/screens/empty.png)

### Help

`?` shows every key.

![All keys](docs/screens/help.png)

## Install

You need Rust (a recent stable version), a C compiler and Claude Code. Made and used on macOS;
Linux is untested.

```sh
git clone git@github.com:WaniAthar/agentdash.git
cd agentdash
cargo install --path .
```

Look around with made-up sessions first. This only writes to `~/.claude/agentdash/sim`:

```sh
agentdash simulate
```

Then connect it to Claude Code:

```sh
agentdash install --dry-run   # shows what would change
agentdash install             # adds hooks to ~/.claude/settings.json, after a backup
agentdash doctor              # checks that everything works
agentdash
```

Restart the Claude Code sessions that were already open. The hooks point at the installed
program, so run `agentdash install` again if you move it.

To remove it: `agentdash install --uninstall`, then delete `~/.claude/agentdash`.

## Keys

Everything can be clicked. The most useful keys, with `?` for the rest:

| Key | |
|---|---|
| `1` `2` `3` `4` | map, list, stream, usage |
| `↑` `↓`, `enter` | choose an agent, talk to it |
| `tab` | next session |
| `n` | next agent that waits for you |
| `t` | through the tools, and every call they got |
| `r`, `space`, `←` `→` | replay, pause, step through time |
| `T`, `z` | bigger timeline, longer timeline |
| `a` | answer in the session's terminal, without leaving (Rex) |
| `/` in a chat | Claude Code's commands (Rex) |

## With and without Rex

In the Rex terminal, agentdash can type into the terminal a session runs in. Slash commands,
pickers, answering permission questions and jumping to a session's tab need that. They go to
the main agent, not to subagents.

Everything else works in any terminal. Messages then travel through the hooks: a busy agent
gets yours after its current step, and an idle session is woken up by it.

## Settings

`~/.config/agentdash/config.toml`. All limits are off by default.

```toml
retention_days = 7          # how long history is kept, 0 = forever
bell = true                 # ring when an agent starts waiting for you

[guards]
max_parallel = 4            # no new subagents while this many are running
budget_tokens = 20000000    # no new subagents once a session has used this much
dashboard_control = true    # `b` pauses new subagents for a session

[prices.opus]               # USD per million tokens, for cost estimates
input = 0.0
output = 0.0
cache_read = 0.0
cache_write = 0.0
```

## Your data

History stays on your machine, in `~/.claude/agentdash`, readable only by you. Tool calls are
stored as short labels, never in full, and keys, passwords and card numbers that are
recognised are masked first. Set `AGENTDASH_NO_PROMPTS=1` to leave your prompts out as well.

agentdash itself goes online for one thing: Claude Code's public commands page, at most once a
day and after an update. For the plan limits it asks your own `claude` program every five
minutes, which uses no tokens.

## Working on it

```sh
cargo test
```

- [docs/EDGE_CASES.md](docs/EDGE_CASES.md): every edge case, and the test that covers it.
- [docs/FINDINGS.md](docs/FINDINGS.md): what Claude Code's hooks really send.
