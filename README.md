# agentdash

A live map of your [Claude Code](https://code.claude.com/docs) agents, in the terminal.

Claude Code is a conversation, and a conversation is one column of text. The work is not: one
agent reads files, another runs the tests, a third has been waiting four minutes for you to
say yes. agentdash shows all of it at once, and lets you step in.

![20 agents at work on the map](docs/map.png)

## What it does

- **Map.** The main agent in the middle, its subagents around it, and the tools they use:
  files, web, search, tests, shell, git. A line lights up when an agent uses one. Every agent
  says in plain words what it is doing.
- **Waiting on.** One line says what is holding things up, and how long that usually takes.
- **Needs you.** A permission or a question turns yellow and rings the bell.
- **Replay.** Drag the timeline, or press `r` to watch your last request again.
- **Chat.** Click an agent to read its conversation and send it a message.
- **Commands.** Type `/` for Claude Code's own commands. The list comes from the version you
  have installed, so it changes when Claude Code does.
- **Usage.** What is left of your plan, whether your pace will last, and which request used
  the most.

![An agent's conversation next to the map](docs/chat.png)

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
