# FINDINGS: what Claude Code 2.1.335 actually sends

What changed by 2.1.358 is listed at the top of [EDGE_CASES.md](EDGE_CASES.md).

Captured 2026-12-03 from one probe session (`/tmp/agentdash-probe`, session `dff9f4da…`):
3 Explore subagents in parallel, 1 general-purpose subagent with `run_in_background`,
2 permission prompts, 1 failed tool in a subagent, 1 failed Bash on the master, a manual
`/compact`. Raw (redacted) payloads: `tests/fixtures/hook_events_probe.jsonl` (65 events,
in order). Transcripts (text stripped, structure and usage kept): `tests/fixtures/transcript/`.

Sources: code.claude.com/docs/en/hooks, /statusline, /monitoring-usage (read 2026-12-03),
plus event names grepped from the installed binary. Docs and binary agree on 34 events.

**Not observed in the probe** (documented only, treat as unverified): `SessionEnd` (the
probe session was still open when analysed), `StopFailure`, `PermissionDenied`,
`SubagentStart`/`Stop` nesting deeper than 1, `idle_prompt` Notification, `PreModelSwitch`,
`TaskCreated`/`TaskCompleted`, `Elicitation*`, `CwdChanged`, `FileChanged`, `Setup`.

## 1. Headline facts that shape the design

| Question | Answer in 2.1.335 | Evidence |
|---|---|---|
| Do tool events inside subagents carry `agent_id` / `agent_type`? | **Yes**, on PreToolUse, PostToolUse, PostToolUseFailure, PostToolBatch, PermissionRequest. Absent on master events. | all 4 subagents' Bash/Read events |
| Is `tool_use_id` present? | Yes on PreToolUse, PostToolUse, PostToolUseFailure, and inside PostToolBatch `tool_calls[]`. **Not** on PermissionRequest, SubagentStart, SubagentStop. | key sets below |
| How to link Agent call ↔ subagent? | **Exact**: Agent PostToolUse `tool_response.agentId` + `tool_use_id`. Also `subagents/agent-<id>.meta.json` has `toolUseId`. No heuristics needed. | 4/4 linked |
| Are Agent calls blocking? | **No. Every Agent call was async**, even the 3 Explore agents not asked to run in background. `tool_input` had no `run_in_background` key; all 4 `tool_response.status = "async_launched"`, PostToolUse 4–12 ms after PreToolUse. | §3 |
| Where is subagent completion? | `SubagentStop` (has `agent_transcript_path`, `last_assistant_message`). Also a `UserPromptSubmit` whose `prompt` is a `<task-notification>` XML block with status + usage. | §3 |
| Does `tool_response` carry usage? | **Not for async launches** (always here). The `<task-notification>` carries `<subagent_tokens>`, `<tool_uses>`, `<duration_ms>`. | §3 |
| What is `subagent_tokens`? | **Final-turn context size** (input + cache_read + cache_write + output of the last API call), NOT cumulative spend. a591: reported 28,415; transcript cumulative 53,611. | §4 |
| Subagent transcripts | `~/.claude/projects/<slug>/<session_id>/subagents/agent-<agent_id>.jsonl` + `agent-<agent_id>.meta.json`. | file listing |
| Internal agents | `SubagentStop` also fires for internal agents with `agent_type: ""` (prompt-suggestion, compaction summariser). Their `agent_transcript_path` **does not exist** on disk, and no SubagentStart precedes them. | `accde11…`, `a74a31d…` |
| Background task list | Stop and SubagentStop carry `background_tasks[]` `{id,type:"subagent",status,description,agent_type}`. On SubagentStop the stopping agent is still listed as `running` (snapshot taken before removal). | §3 |
| Master liveness | `~/.claude/sessions/<pid>.json` has `pid`, `sessionId`, `status` (`idle`…), `statusUpdatedAt`, `kind`, `cwd`. Usable for stale detection (pid gone, no SessionEnd). Undocumented. | `8520.json` |

## 2. Fields per event (observed)

Common to almost all: `session_id`, `transcript_path`, `cwd`, `hook_event_name`,
`scratchpad_dir`, `prompt_id` (absent before first prompt). Tool-context events add
`permission_mode`, `effort` (`{level}`). Inside a subagent: `agent_id`, `agent_type`.

| Event | Event-specific fields seen | Fires in subagent? |
|---|---|---|
| SessionStart | `source` (`startup`, `compact`), `model` | n/a. Re-fires with `source:"compact"` after /compact |
| InstructionsLoaded | `file_path`, `memory_type`, `load_reason`, `parent_file_path`? | – |
| UserPromptSubmit | `prompt`, `permission_mode` | no. **Also fires for each `<task-notification>`** |
| PreToolUse | `tool_name`, `tool_input`, `tool_use_id` | yes, with agent_id |
| PermissionRequest | `tool_name`, `tool_input`, `permission_suggestions` (no `tool_use_id`) | yes, with agent_id |
| Notification | `notification_type` (`permission_prompt`), `message` | master only. **Subagent PermissionRequest produced no Notification** |
| PostToolUse | `tool_response`, `tool_use_id`, `duration_ms` | yes |
| PostToolUseFailure | `error` (text), `is_interrupt`, `duration_ms`, `tool_use_id` | yes |
| PostToolBatch | `tool_calls[] {tool_name,tool_input,tool_use_id,tool_response}` | yes, per agent |
| SubagentStart | `agent_id`, `agent_type` only (no `tool_use_id`, no description) | – |
| SubagentStop | `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, `background_tasks`, `session_crons`, `stop_hook_active` | – |
| Stop | `last_assistant_message`, `background_tasks`, `session_crons`, `stop_hook_active` | master only |
| MessageDisplay | `turn_id`, `message_id`, `index`, `final`, `delta` | master only, low volume here |
| PreCompact | `trigger` (`manual`), `custom_instructions` | – |
| PostCompact | `trigger`, `compact_summary` (large: full summary text) | – |

## 3. The Agent tool, end to end (observed order)

```
PreToolUse  Agent  tool_use_id=T  tool_input{description,prompt,subagent_type}
PostToolUse Agent  tool_use_id=T  tool_response{isAsync:true,status:"async_launched",agentId:A,
                                  description,prompt,resolvedModel,outputFile,canReadOutputFile,
                                  canContinueAgent}           (4–12 ms later)
SubagentStart      agent_id=A agent_type   (order vs PostToolUse varies: before OR after)
... PreToolUse/PostToolUse/PostToolBatch with agent_id=A ...
SubagentStop       agent_id=A agent_transcript_path last_assistant_message
Stop               (master turn ends; background_tasks lists A as running)
UserPromptSubmit   prompt="<task-notification><task-id>A</task-id><tool-use-id>T</tool-use-id>
                   <status>completed</status><result>…</result>
                   <usage><subagent_tokens>N</subagent_tokens><tool_uses>n</tool_uses>
                   <duration_ms>ms</duration_ms></usage></task-notification>"
```

Consequences:
- PostToolUse on Agent means **launched**, never **done**. Done = SubagentStop.
- The master often hits `Stop` (status idle) while children still run. The dashboard must
  show "idle, 2 subagents running", not "idle".
- `SubagentStart` arriving before the Agent PostToolUse is normal; link on `agentId` when
  PostToolUse arrives, or via `meta.json.toolUseId`.
- Parsing `<task-notification>` out of the UserPromptSubmit prompt is the only hook-side
  source of reported usage. Store only the parsed numbers and status, not the prompt.
- `canContinueAgent: true` / SubagentStart "fires on resume": one agent_id may start and
  stop more than once. Model status as a state machine, not a one-shot.

## 4. Transcripts

- Main: `~/.claude/projects/<cwd-slug>/<session_id>.jsonl` (slug = cwd with `/` → `-`,
  `/tmp` resolved to `/private/tmp` on macOS).
- Line `type`s seen: `assistant`, `user`, `system` (`compact_boundary`, `turn_duration`,
  `stop_hook_summary`), `attachment`, `api-request`, `api-request-blob`,
  `api-request-shape`, `queue-operation`, `ai-title`, `mode`, `permission-mode`,
  `last-prompt`, `session-owner`, `file-history-snapshot`, `tools-used`, `atis-latch`.
  Only `assistant` matters for tokens; everything else is skipped.
- `assistant` lines: `message.id`, `message.model`, `message.usage`, `message.content[]`
  (one content block per line), `requestId`, `isSidechain`, `agentId` (subagent files),
  `timestamp`.
- **Duplicates confirmed**: one API response is written as N lines (one per content block),
  each repeating the identical `usage`. Dedupe by `message.id`. Up to 4 lines per id seen.
- `usage` keys: `input_tokens`, `output_tokens`, `cache_read_input_tokens`,
  `cache_creation_input_tokens`, `cache_creation{ephemeral_5m_input_tokens,
  ephemeral_1h_input_tokens}`, `output_tokens_details{thinking_tokens}`, `iterations[]`,
  `service_tier`, `speed`. Cache writes here were all 1h (relevant for cost).
- Context % = `input + cache_read + cache_creation` of the last deduped assistant message
  (same formula the statusLine docs use).
- `compact_boundary` system line has `compactMetadata{trigger, preTokens, postTokens,
  durationMs}`: a free compaction record.
- Tool counts: `tool_use` blocks in deduped content (each block is its own line, so count
  lines with a `tool_use` block, unique by block `id`).

## 5. Hook system capabilities relevant to agentdash

- 34 events. Exit 2 blocks on PreToolUse with stderr shown to Claude: **budget / max-parallel
  guards are feasible** with a PreToolUse matcher `Agent` (the tool is named `Agent`, not
  `Task`, in this version; match `Agent|Task` for safety).
- Plain stdout is injected into context on SessionStart, UserPromptSubmit,
  UserPromptExpansion, PostModelSwitch. The hook must print nothing there.
- Default hook timeout 600 s; SessionEnd shares a **1.5 s** total budget. Our hook must be fast
  anyway.
- `async: true` exists for command hooks. Not used: synchronous insert under 10 ms is
  simpler and keeps ordering. Could be revisited if latency becomes a problem.
- **WorktreeCreate / WorktreeRemove must NOT be registered**: a command hook on WorktreeCreate
  replaces worktree creation (must print the path). The capture hook skipped them; the real
  installer will too.
- `MessageDisplay` fires per streamed delta and adds nothing for us. Skip it.
- statusLine stdin gives `context_window.used_percentage`, `cost.total_cost_usd`,
  `model`, `session_id`, `transcript_path`, and runs on each assistant message (300 ms
  debounce, in-flight run cancelled on new trigger), so `agentdash statusline` can use
  stdin for the session's own numbers and the DB for subagent counts.

## 6. OpenTelemetry (optional path, not built in)

Available: `CLAUDE_CODE_ENABLE_TELEMETRY=1`, exporters `otlp|prometheus|console`.
`claude_code.token.usage` / `claude_code.cost.usage` with `query_source`
(`main`/`subagent`) and `agent.name`; `claude_code.api_request` events carry `agent_id`,
`parent_agent_id` (v2.1.310+). There is **no file exporter**, so feeding agentdash would need
a local OTLP receiver. Out of scope for v1; README will document it. Transcripts already give
per-agent tokens without it.

## 7. What this changes in the original plan

1. "PostToolUse may fire at launch for background agents": in this version it fires at launch
   for **all** agents. Completion is SubagentStop, always.
2. "Attribute tools only when one subagent runs": unnecessary. `agent_id` is on every
   subagent tool event, so attribution is exact. Keep the "unattributed" fallback only for
   payloads missing `agent_id` (older versions).
3. "Tokens reported vs parsed": reported = `subagent_tokens` from `<task-notification>`
   (final context), parsed = transcript cumulative sum. Label them "final ctx (reported)"
   and "total (transcript)", since they measure different things.
4. Linking order + prompt-prefix heuristic: not needed for 2.1.335; kept only as fallback.
5. Internal agents (`agent_type: ""`, no SubagentStart, missing transcript): hide by default
   or label "internal".
6. Stale detection: use `~/.claude/sessions/<pid>.json` + pid liveness as an extra signal
   beside "no events for N min". Undocumented file: parse defensively, optional.
7. The guard matcher is `Agent` (plus `Task` for older versions).
