# Old-TUI parity (ticket #13)

The coverage rule for the deletion: every behaviour the old tests covered is
covered by a test of the new single-screen workspace, or the loss is recorded
here and agreed. Read the old test names and bodies, mapped below.

Prior art: none read for this note beyond the repo itself. The alternative to
this mapping — keeping the old tests running against the deleted code — is not
a deletion at all, so it was rejected. What breaks next: the `connect_cli`
`/connect` tests that drove the line chat are deleted with it; `/connect`
itself lives on in `forge::chat_shared` and is covered from the workspace
chat pane.

## `tests/tui_cli.rs` (real `forge tui` binary in a PTY, deleted)

- `a_typed_y_reaches_the_session_that_is_waiting` — watching a session and
  answering its approval. Covered by
  `chat_pane_cli::chat_approves_a_tool_call_and_shows_the_result` (real binary
  in a PTY, types `y` at the approval, asserts the marker file exists and the
  trace orders `approval.required < approval.decision < tool.result`).
- `leaving_the_view_does_not_touch_the_session` — closing the viewer never
  stops the run. Covered by
  `server::a_pane_keeps_running_after_its_client_disconnects` (protocol level)
  and `chat_pane_cli::chat_pane_splits_and_closes_without_killing_the_session`
  (the session outlives its pane at TUI level).
- `into_a_pipe_it_refuses_with_a_usage_error` — LOST: the `forge tui`
  subcommand is deleted, so there is nothing to refuse. Piped use without a
  prompt is still a usage error, covered by
  `ps_cli::without_a_prompt_forge_wants_a_terminal_to_chat_on`.
- `a_message_typed_in_the_watch_pane_reaches_the_running_session` — messaging
  a running session. Covered at protocol level by
  `server_sessions::saying_something_mid_run_arrives_next_turn`, and at TUI
  level by `chat_pane_cli::chat_denies_with_a_reason_and_queues_it_for_the_next_turn`
  (denial text typed mid-run is queued as the next turn's message; the event
  text is asserted).
- `the_watch_pane_shows_a_terminal_the_session_is_running` — showing a
  session's terminals. The old terminal list is replaced by panes. Covered by
  `workspace_tui_cli::opens_on_the_folders_space_and_typing_reaches_the_shell`
  (typing reaches the focused shell pane; server snapshot asserts the text)
  and `workspace_server::formatted_carries_colours_cursor_and_text_together`.
- `a_line_typed_in_the_pane_arrives_at_the_terminal` — typing into a terminal
  (F3). Replaced by typing directly into shell panes. Covered by the same
  `opens_on_the_folders_space_and_typing_reaches_the_shell`.
- Scrolling the transcript (old `watch.rs` unit tests: Up/Down, PgUp/PgDn,
  Home/End with the offset counted in rows from the end). Covered by
  `workspace_mouse::wheel_scrolls_history_and_output_returns_to_live`.

## `tests/pty.rs` (old `tools::pty` + `session::terminals`, deleted)

The layer is deleted: server-hosted panes (emulator + `pane_*` tools) replace
it. The model-facing `pty_*` tools were already unregistered in ticket #7,
pinned by `pane_tools::the_old_pty_tools_are_gone_from_the_model`.

- `a_viewer_reads_a_terminal_without_taking_anything_from_the_model` —
  covered by `pane::lines_that_scrolled_off_are_in_the_tail_and_continue_into_the_screen`
  (reads do not consume) and
  `pane_tools::pane_read_shows_the_pane_and_needs_no_approval`.
- `a_finished_terminal_is_listed_as_exited_with_its_code` — covered by
  `pane::dropping_a_pane_stops_its_program` and the pane lifecycle test
  `pane_tools::create_split_close_and_list_cover_the_lifecycle`.
- `a_viewer_that_falls_behind_is_told_it_missed_something` — covered by
  `pane::the_tail_is_bounded_by_what_was_asked_and_by_what_exists`.
- `there_is_nothing_to_read_from_a_terminal_that_does_not_exist` — no direct
  new test; reading a missing pane is a server error path, not a behaviour the
  new screen exposes. LOST (intentionally: unknown-pane reads are errors, and
  the new screen never shows dead panes as readable).
- `what_a_person_types_reaches_the_program` — covered by
  `pane::typed_input_reaches_the_program_and_its_answer_is_on_screen`.
- `the_model_and_a_person_can_both_type_and_neither_line_is_torn` — covered
  by `pane_tools::person_typing_blocks_the_agent_write_and_it_can_retry`
  (stronger rule: the agent write is rejected within 2 s of a person
  keystroke, so lines cannot tear).
- `typing_to_nothing_or_too_much_is_an_error_not_a_hang` — covered by the
  pane input bounds in `pane_tools` (oversized writes are validation errors)
  and the typing-priority rejection above. The exact byte-limit test is LOST
  (intentionally: the bound moved to `pane_send` validation).

## `tests/control.rs`, terminal parts (deleted)

`Request::Terminals`, `Request::ReadTerminal`, `Request::Type` and
`offer_terminals` are deleted with the old per-session watch path. The kept
parts (approve, cancel, socket privacy, stale sockets) still serve old workers
through `forge attach`. Mapping:

- `a_viewer_gets_an_answer_about_the_terminals`,
  `a_session_with_no_terminals_to_offer_answers_with_none`,
  `asking_a_session_that_is_not_running_says_so` (terminal variant) —
  replaced by the pane lifecycle test
  `pane_tools::create_split_close_and_list_cover_the_lifecycle` (list/create/
  close over the server protocol).
- `typing_is_done_before_the_answer_so_lines_stay_in_order`,
  `a_refused_write_comes_back_as_a_reason`,
  `a_session_that_can_only_be_watched_says_it_cannot_be_typed_to`,
  `a_session_with_no_terminals_at_all_refuses_too` — replaced by
  `pane_tools::person_typing_blocks_the_agent_write_and_it_can_retry` and
  `pane_tools::pane_send_asks_in_work_and_full_and_is_denied_in_plan`
  (write ordering and refusal reasons over the server protocol).

## `tests/chat_cli.rs` (old line chat, deleted)

Plain `forge` on a terminal opens the workspace now; the piped line chat is
gone. Mapping to `tests/chat_pane_cli.rs` (real binary in a PTY):

- `each_line_is_a_turn_of_one_conversation` — covered by
  `chat_streams_a_reply_as_the_first_pane` (message, streamed reply, event
  trace `run.start user.message assistant.message run.end`).
- `an_approval_is_answered_at_the_same_prompt` — covered by
  `chat_approves_a_tool_call_and_shows_the_result`.
- `ctrl_c_stops_the_run_and_the_next_line_is_not_swallowed` — covered by
  `ctrl_c_cancels_the_run_without_closing_the_app`.
- `ctrl_d_leaves` / `ctrl_c_at_the_prompt_leaves` — leaving is now prefix-`q`;
  covered by every chat-pane test's `quit`, and terminal restore by
  `workspace_tui_cli::terminal_is_restored_after_quit`. The exact Ctrl-D/C
  keystrokes in a line prompt are LOST (intentionally: no line prompt left).
- `resume_without_a_prompt_continues_that_session` — covered by
  `resume_model_and_context_window_flags_stay_in_the_workspace` (`--resume`
  rides along to the workspace) and
  `server_sessions::resume_appends_to_the_same_log` (same log, two runs).

## `tests/connect_cli.rs`, line-chat parts (deleted)

Five tests drove `/connect` and `/logout` through the deleted line chat.
`/connect` itself is unchanged (`forge::chat_shared`, shared with the chat
pane). Mapping:

- `connecting_hides_the_key_stores_it_privately_and_keeps_it_out_of_the_log`
  — echo-off covered by
  `chat_pane_cli::first_run_without_a_key_opens_connect_without_echoing_it`;
  private storage covered by the `credentials` unit tests; log-cleanliness by
  the shared `Connections` flow (commands never become messages). The exact
  combined assertion is LOST (intentionally: no line prompt left to type it at).
- `a_model_that_fails_the_probe_leaves_nothing_behind`,
  `logout_removes_the_key_and_the_next_session_has_none`,
  `a_first_run_with_no_key_opens_the_chat_and_connect_makes_it_usable_at_once`,
  `logging_out_of_the_provider_in_use_disconnects_it_at_once` — covered by
  `chat_pane_cli::chat_supports_help_new_logout_and_ctrl_c` (`/logout`) and
  `first_run_without_a_key_opens_connect_without_echoing_it` (`/connect`
  making the same pane usable at once). The kept
  `a_new_session_uses_the_provider_key_and_model_that_were_chosen` (headless,
  no chat) stays.
