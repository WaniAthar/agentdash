# Edge cases

Written before the code. Every row names the test that pins it (`file::test`).
Facts marked † were observed on Claude Code 2.1.358 (30 Dec 2026), after FINDINGS.md.

New facts since FINDINGS.md:

- † Foreground subagents fire **no** `SubagentStart` / `SubagentStop`. They appear with their
  first tool call and finish with the parent's Agent `PostToolUse` (`status: "completed"`).
- † Plugins that poll an MCP tool from their own UI fire tool hooks too, with ids that start
  `toolu_plugin_`. One such plugin wrote 314k rows in a week and made idle sessions look busy.
- † `~/.claude/sessions/<pid>.json` has `status` (`busy` / `idle`), `name`, `statusUpdatedAt`.
- † `subagents/agent-<id>.meta.json` has `toolUseId`: an exact link while the agent still runs.
- † `additionalContext` from a subagent's `PostToolUse` reaches that subagent, not its parent.
- † `claude -p` waits for `asyncRewake` hooks before it exits. `CLAUDE_CODE_ENTRYPOINT` is `cli`
  in a terminal session and `sdk-cli` under `-p`.
- Pressing Esc fires no `Stop` hook. The transcript gets `[Request interrupted by user]`.

## A. No agents

| # | Case | Expected | Test |
|---|---|---|---|
| A1 | No DB file | Empty state that says what to do; no crash | `tui::no_database` |
| A2 | DB exists, zero events | Empty state | `tui::empty_database` |
| A3 | Only ended / stale sessions | "nothing running", count of hidden ones, key to show them | `tui::only_ended_sessions` |
| A4 | Filter matches nothing | Says the filter is the reason, not "no agents" | `tui::filter_matches_nothing` |
| A5 | Every key, click, wheel and paste with zero rows | No panic, nothing sent | `tui::every_key_with_no_agents` |
| A6 | DB deleted or replaced while open | Reloads the new file | `tui::database_replaced_while_open` |

## B. What is it doing right now

| # | Case | Expected | Test |
|---|---|---|---|
| B1 | Every built-in tool | Plain words: "Searching the web", "Finding files", "Running tests" | `activity::tools_read_as_plain_words` |
| B2 | MCP tool | "Getting jira issue · atlassian", never the raw `mcp__…` name | `activity::mcp_names_are_humanised` |
| B3 | Unknown / empty tool name | Generic but truthful label | `activity::unknown_tools` |
| B4 | Running, no tool in flight | "Thinking", or "Writing a reply" once text lands | `state::between_tools_is_thinking_or_writing` |
| B5 | Parallel tools, one finishes | Shows the one still running, "+N" for more | `state::parallel_tools` |
| B6 | Parallel tools, one needs approval, another finishes | Still "waiting for you" | `state::approval_survives_other_tools_finishing` |
| B7 | AskUserQuestion / ExitPlanMode | "waiting for you", no permission event needed | `state::questions_wait_for_you` |
| B8 | Plugin UI polling (`toolu_plugin_`) | Not stored, not shown, no message delivered into it | `cli::plugin_ui_calls_are_ignored`, `db::load_skips_plugin_rows` |
| B9 | Command with a description from the agent | Status shows the description; an approval prompt always shows the real command | `state::commands_use_their_description`, `chat::command_descriptions` |
| B10 | Status on screen | Every row says what its agent is doing, and for how long | `tui::rows_say_what_each_agent_is_doing` |

## C. Idle, stopped, gone

| # | Case | Expected | Test |
|---|---|---|---|
| C1 | Turn finished | Idle, "your turn" | `state::idle_is_not_waiting` |
| C2 | `idle_prompt` notification | Stays idle; not "needs you" | `state::idle_is_not_waiting` |
| C3 | Idle for hours, process alive | Still idle, never stale | `state::alive_process_is_never_stale` |
| C4 | Process died, no SessionEnd | Stale at once, not after 15 min | `state::dead_process_is_stale_at_once` |
| C5 | Esc pressed mid-turn (no Stop hook) | Main → idle "interrupted"; subagent → stopped | `state::interrupt_without_stop_hook` |
| C6 | Registry says idle, hooks say running | Idle, unless a newer hook event says otherwise | `state::registry_idle_heals_missed_stop` |
| C7 | Subagent killed | "stopped", not "failed" | `state::killed_is_stopped_not_failed` |
| C8 | Session ended, then resumed | Live again, clock running, old end time gone | `state::resume_after_end` |
| C9 | Agent failed, then continued | Running again; the old failure does not stick | `state::continued_agent_clears_old_failure` |
| C10 | Auto-compaction mid-turn | Compacting, then back to running, not idle | `state::compaction_restores_previous_status` |
| C11 | Idle main with subagents still running | "Waiting for N agents" | `state::idle_main_with_working_subagent` |
| C12 | Open session with no events in 24 h, or from before agentdash was installed | Listed as idle, with its conversation | `tui::open_idle_session_is_listed` |

## D. Subagents

| # | Case | Expected | Test |
|---|---|---|---|
| D1 | Launched, no event from it yet | A "Starting" row | `state::launch_shows_before_first_event` |
| D2 | Parallel same-type foreground agents | Linked exactly through meta.json | `state::meta_links_beat_order` |
| D3 | Foreground agent, no start/stop events | Appears, runs, finishes | `state::foreground_agent_without_start_stop` |
| D4 | Turn ends or new prompt with a launch that never started | Ghost row removed (it would also trip `max_parallel`) | `state::ghost_launch_is_dropped` |
| D5 | Selected "Starting" row becomes a real agent | Selection and chat follow it | `tui::selection_follows_agent` |
| D6 | Selected session ends and would be hidden | Stays visible while selected | `tui::selected_session_stays_visible` |
| D7 | Two busy sessions interleave events | Rows do not swap places | `state::busy_sessions_do_not_swap` |
| D8 | Subagent woken by a message hands back its report; no stop event follows | Done, not "Thinking" forever; working again if woken again | `state::handback_ends_the_subagent` |

## E. Chat history

| # | Case | Expected | Test |
|---|---|---|---|
| E1 | Prompt, thinking, text, tool, result | One conversation, results under their call | `chat::a_turn_reads_like_a_conversation` |
| E2 | Transcript missing | Explains why, keeps polling | `tui::chat_without_transcript` |
| E3 | Half-written last line | Held back, shown once complete | `chat::partial_line_waits` |
| E4 | Malformed / unknown lines | Skipped | `chat::garbage_is_skipped` |
| E5 | Truncated or replaced file | Starts over, no duplicates | `chat::truncation_starts_over` |
| E6 | Huge transcript | Only the last 8 MB is parsed, and it says so | `chat::huge_file_reads_the_tail` |
| E7 | Card numbers, keys, tokens in any part | Redacted before display, also across the clip edge | `chat::everything_is_redacted` |
| E8 | System reminders, hook noise, command wrappers | Hidden | `chat::noise_is_hidden` |
| E9 | Terminal escape codes in tool output | Stripped (they could drive the terminal) | `chat::escape_codes_are_stripped` |
| E10 | Emoji, CJK, long unbroken strings, zero width | Wrapped without panic or overflow | `chat::wrap_handles_wide_and_long` |
| E11 | Prompt typed while the agent was busy | Shown as your message | `chat::queued_prompts_show` |
| E12 | Scrolled up while new lines arrive | View does not move; "N new" shown | `tui::scroll_position_holds` |
| E13 | Tool failed / still running | Marked ✖ / shown as running | `chat::tool_outcomes` |
| E15 | Hand-backs, launch receipts, messages between agents | Plain words, no tags or duplicates | `chat::agent_plumbing_reads_like_words` |
| E14 | Open any agent | Its own conversation, not its parent's | `tui::chat_shows_the_conversation` |

## F. Sending messages

| # | Case | Expected | Test |
|---|---|---|---|
| F1 | Agent busy | Delivered with its next tool result, once | `cli::message_reaches_running_agent_once` |
| F2 | Message for a subagent | Only that subagent gets it, not the main agent or a sibling | `cli::message_reaches_only_its_target` |
| F3 | Agent about to stop | Delivered at Stop, and it continues | `cli::message_at_stop_continues_the_turn` |
| F4 | Session idle | `agentdash wait` wakes it (exit 2) | `cli::waiter_wakes_idle_session` |
| F5 | Idle, but you type in the terminal instead | Waiter exits quietly | `cli::waiter_leaves_when_turn_starts` |
| F6 | Two waiters, or waiter and hook racing | Exactly one delivers | `inbox::claim_is_exactly_once`, `cli::newer_waiter_replaces_older` |
| F7 | Subagent already finished | Handed to the main agent with the id to continue | `cli::message_to_finished_subagent_goes_to_parent` |
| F8 | Session ended / stale / launch failed | Refused with the reason and the resume command | `inbox::reach_is_honest` |
| F9 | Empty or whitespace message | Not sent | `tui::blank_message_is_not_sent` |
| F10 | Longer than the 10,000 character hook limit | Refused, draft kept; many small ones are batched | `inbox::long_messages`, `inbox::batch_fits_hook_limit` |
| F11 | Secrets in the message | Redacted before it is stored | `inbox::stored_text_is_redacted` |
| F12 | No message queued | Hook prints nothing at all | `cli::garbage_and_context_events_are_silent` |
| F13 | Multi-line paste | Goes in the draft, does not send early | `tui::paste_does_not_send` |
| F14 | Selection changes with a half-typed draft | Draft stays with its agent | `tui::drafts_belong_to_their_agent` |
| F15 | Sent, not yet delivered | Shown as queued; can be withdrawn | `tui::queued_message_can_be_withdrawn` |
| F16 | DB from an older agentdash | Upgraded in place | `db::old_schema_is_upgraded` |
| F17 | Send from the chat | Queued for that agent and no other | `tui::typed_message_is_queued_for_that_agent` |
| F18 | Send to an ended session | Refused, the text stays in the box | `tui::message_to_ended_session_is_refused_and_kept` |
| F19 | Waiter gets broken input | Exits, never hangs | `cli::waiter_never_hangs_on_bad_input` |
| F21 | `claude -p`, SDK apps | No waiter: they do not exit before their hooks do † | `cli::waiter_never_holds_up_scripts` |
| F22 | Claude refuses a message because it arrives as a notification † | Told at session start; real messages carry the session's code | `cli::messages_carry_the_code_claude_was_given`, `inbox::delivered_text_says_whose_it_is` |
| F23 | Taken back after delivery | Refused: it is already on its way | `inbox::withdraw_only_before_delivery` |
| F20 | Editing emoji and CJK | Cursor moves by character | `tui::editing_is_unicode_safe` |

## G. Screen

| # | Case | Expected | Test |
|---|---|---|---|
| G1 | Any size from 1×1 to 300×100, any tab or popup | No panic | `tui::every_size_every_view` |
| G2 | Narrow terminal | One pane at a time; Enter opens chat, Esc returns | `tui::narrow_shows_one_pane` |
| G3 | Click an agent | Selects it and opens its chat | `tui::click_opens_chat` |
| G4 | Wheel over list / chat | Scrolls what is under the pointer | `tui::wheel_scrolls_under_pointer` |
| G5 | More agents than rows | Selection stays in view, clicks still hit the right row | `tui::long_list_scrolls_and_clicks` |
| G6 | Agent starts waiting | Banner, jump key (also past a filter), one bell per wait | `tui::attention_banner_and_bell` |
| G7 | Session with many agents | Can be folded; the row keeps the count | `tui::folding_hides_subagents` |
| G8 | Quit keys | `q` and ctrl-c quit from the list; `q` typed in a message and extra Esc do not | `tui::quit_keys` |

## H. Useful, not just live

| # | Case | Expected | Test |
|---|---|---|---|
| H1 | Same call fails 3+ times in a row | "failing repeatedly" alert | `state::repeated_failure_alert` |
| H2 | Context nearly full | Alert before compaction hits | `state::context_alert` |
| H3 | One tool call running very long | Alert with the duration | `state::long_call_alert` |

## I. The map

| # | Case | Expected | Test |
|---|---|---|---|
| I1 | Parallel calls, out of order results | Each call has its own start, end and outcome | `calls::pairs_start_and_end` |
| I2 | Turn ends, is interrupted, or session closes with a call open | The call ends there; it is not a failure and not used for estimates | `calls::unfinished_calls_end_with_the_turn` |
| I3 | Background report arrives while a call runs | The call goes on | `calls::reports_do_not_end_calls` |
| I4 | Approval prompt, denied call, blocked agent launch | Time waiting for you is kept apart from time working; denied and blocked are failures | `calls::approval_time_is_yours` |
| I5 | "Usually takes" with no, one, or several earlier runs | Silent below two runs; median, never counting itself or cut-off runs | `calls::usual_needs_two_runs` |
| I6 | Requests: queued prompt, background report, still running, no prompt seen | One entry per thing you asked; a report continues the last one | `calls::turns_are_what_you_asked` |
| I6b | † Session resumed: "ended", then tool calls without a new prompt | Still the same request, still at work | `calls::work_goes_on_after_a_resume` |
| I6c | What everything waits for, with and without earlier runs | One line in plain words, "about 40s left" or "slower than normal" | `map::waiting_on` |
| I7 | A subagent finishes while others work | The others keep their place | `map::places_are_stable` |
| I8 | More than eight subagents at once | More rings: names up to 24, dots up to 56, the rest counted; everyone answers to the pointer | `map::a_crowd_fits`, `map::places_are_stable` |
| I8b | More subagents than the timeline has lines | It scrolls with the wheel over the names, says which part is shown, and follows the selection | `map::long_timeline_scrolls` |
| I8d | Agents come and go | The timeline keeps one height, so the map never moves or shrinks; `T` makes the timeline bigger | `map::the_map_stays_put` |
| I8e | Many finished, few still at work | Those at work are the ones in view on the timeline | `map::timeline_shows_who_works` |
| I8f | Agents finish | They leave the map and the timeline after a few seconds (failed ones after a minute and a half); `T`, going back in time and the list still have them; ↑↓ skip them on the map | `map::finished_agents_leave` |
| I8c | A plugin fills the database with its own calls | Reading what is new stays instant | `db::news_is_cheap` |
| I9 | Pointer over an agent, a tool, a session, a block, nothing | A card for it, or none | `map::hover_explains` |
| I9b | A click or a drag moves the map under a pointer that stays where it is | No card and nothing dimmed until the pointer moves | `map::no_card_after_a_click`, `map::dragging_dims_nothing` |
| I10 | Click an agent, type, enter | The message goes to that agent; esc closes the chat | `map::click_agent_and_talk` |
| I11 | Click a tool, then a call in its list | Every call there; the map goes to that moment | `map::click_tool_then_call` |
| I12 | Click "You" | What you asked and what came of it | `map::click_you` |
| I13 | Click or drag on the timeline | The moment under the pointer; map and chat both show it | `map::timeline_goes_back` |
| I13b | Conversation while looking at the past | As it was then; a message still goes out now | `map::chat_goes_back_too` |
| I14 | New events while looking at the past | The view stays; live again at the end or with `l` | `map::past_stays_put` |
| I15 | Replay with long quiet stretches | Skipped | `map::replay_skips_quiet` |
| I16 | Everything above without a mouse | Works | `map::keys_do_it_all` |
| I17 | Every size, pointer over every cell, clicks everywhere, no agents | No panic | `map::every_size_every_cell` |
| I18 | Going to a session's terminal: unknown process, other terminal, odd environment | Says so, runs nothing | `live::rex_block_is_strict`, `map::terminal_unknown` |

## J. Commands and the real terminal

Commands are typed into the terminal the session runs in, so they are the real thing. This needs Rex.

| # | Case | Expected | Test |
|---|---|---|---|
| J1 | Type `/` in a message | A menu with descriptions; typing narrows it; arrows, tab, enter, click; esc closes only the menu | `terminal::menu_like_claude_code` |
| J2 | Where the list comes from | Claude Code itself, asked each time the menu opens, for that folder (skills and plugins too) | `claude::reads_the_command_list`, `terminal::menu_asks_claude_code` |
| J2b | Commands Claude Code does not list, because they only exist on screen | From its manual, read again after an update; not the ones that were removed or need a newer version; a built-in list while offline | `claude::commands_follow_the_manual`, `claude::manual_is_kept_per_version` |
| J3 | `/tmp/x is full`, `/`, `/Users/me` | A message, not a command | `claude::what_is_a_command` |
| J4 | Send a command | Typed at the prompt, then enter; nothing is queued | `terminal::command_runs_in_the_terminal` |
| J5 | The command opens a picker (`/model`, `/resume`, `/btw`) | It shows up here, keys go to it, and the chat is back when it closes | `terminal::picker_shows_up_here` |
| J6 | That terminal has a half-typed message | Nothing is typed there; the command stays in the box here | `terminal::never_disturbs_a_draft` |
| J7 | That terminal is asking something | Nothing is typed; the question shows up here | `terminal::question_first` |
| J8 | Not in Rex, or no process | Says so, keeps what you typed, queues nothing | `terminal::command_without_a_terminal` |
| J9 | Command typed to a subagent | Says that commands go to the main agent | `terminal::command_to_a_subagent` |
| J10 | Message to an idle session nobody can wake | Typed as a normal prompt; queued as before if that is not possible | `terminal::message_wakes_an_idle_session` |
| J11 | `a` on the map while an agent waits for approval | Its question, here; your keys answer it | `terminal::answer_from_the_map` |
| J12 | ctrl-c, ctrl-q, q, esc, arrows, paste while its terminal is shown | ctrl-c and ctrl-q come back here and never reach Claude Code; the rest goes there, in order | `terminal::keys_reach_it_in_order` |
| J13 | The terminal is closed while shown | Back to agentdash with a word about it | `terminal::terminal_goes_away` |
| J14 | Screen contents: colors, skipped cells, links, wide characters, garbage | Drawn or ignored, never a panic | `rex::screen_contents` |
| J15 | Grey suggestion, real draft, picker, shell prompt | Only a real draft counts as one; only the message box counts as free | `rex::prompt_or_not` |
| J16 | Control characters in a message | Removed: it cannot press keys | `terminal::control_characters_are_removed` |
| J17 | Two open sessions in the same folder | Told apart by name, or by id | `terminal::same_folder_different_names` |
| J18 | A session is found before its transcript exists | The conversation appears when the file does | `terminal::transcript_that_comes_later` |

## K. Usage

| # | Case | Expected | Test |
|---|---|---|---|
| K1 | Plan limits | How much is left, when it resets | `claude::reads_the_limits`, `usage::how_much_is_left` |
| K2 | API key, older version, nonsense, no answer | Token counts, and a line that says why | `claude::limits_that_are_not`, `usage::without_a_plan` |
| K3 | Pace: too early, fine, runs out before the reset | Silent, "about 70% by then", or the time it runs out | `claude::pace` |
| K4 | Cached tokens | Count a tenth, so long chats are not blown up | `usage::where_it_went` |
| K5 | Which request used the most, and subagents | Counted to the request that started them, each minute once | `usage::where_it_went` |
| K7 | Claude Code has a proposal to use less | `f` puts it in the message box; it is sent only with enter | `usage::fix_is_only_a_draft` |
| K6 | Click a session or a request | Its chat, or that moment on the map | `usage::click_goes_there` |

## Known limits

- After you approve a permission prompt, no hook fires until the tool finishes. The row can
  read "waiting for you" while the approved tool runs, unless the session registry corrects it.
- Thinking text is usually absent from transcripts, so the chat shows that the agent thought,
  not what it thought.
- Replies appear per finished block, not per token. Token streaming would need a hook process
  per delta.
- Outside Rex, commands and answers to permission prompts are not possible from the dashboard.
