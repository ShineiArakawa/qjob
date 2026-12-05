# Python test map

Maps each Python test to its Rust counterpart, or records why it was not ported.

| Python test | Rust test | Note |
| --- | --- | --- |
| `tests/test_parser.py::TestFullDirectives::test_name` | `qjob-core::directive::tests::full_directives::name` |  |
| `tests/test_parser.py::TestFullDirectives::test_cpus` | `qjob-core::directive::tests::full_directives::cpus` |  |
| `tests/test_parser.py::TestFullDirectives::test_gpus` | `qjob-core::directive::tests::full_directives::gpus` |  |
| `tests/test_parser.py::TestFullDirectives::test_walltime_hhmmss` | `qjob-core::directive::tests::full_directives::walltime_hhmmss` |  |
| `tests/test_parser.py::TestFullDirectives::test_walltime_mmss` | `qjob-core::directive::tests::full_directives::walltime_mmss` |  |
| `tests/test_parser.py::TestFullDirectives::test_priority_word_low` | `qjob-core::directive::tests::full_directives::priority_word_low` |  |
| `tests/test_parser.py::TestFullDirectives::test_priority_word_normal` | `qjob-core::directive::tests::full_directives::priority_word_normal` |  |
| `tests/test_parser.py::TestFullDirectives::test_priority_word_high` | `qjob-core::directive::tests::full_directives::priority_word_high` |  |
| `tests/test_parser.py::TestFullDirectives::test_priority_numeric` | `qjob-core::directive::tests::full_directives::priority_numeric` |  |
| `tests/test_parser.py::TestFullDirectives::test_env_keys` | `qjob-core::directive::tests::full_directives::env_keys` |  |
| `tests/test_parser.py::TestFullDirectives::test_script_path_is_set` | (not ported) | Directives has no script_path field in the Rust design; the caller keeps the path it passed in |
| `tests/test_parser.py::TestFullDirectives::test_all_directives_combined` | `qjob-core::directive::tests::full_directives::all_directives_combined` |  |
| `tests/test_parser.py::TestDefaults::test_cpus_default` | `qjob-core::directive::tests::defaults::cpus_default` |  |
| `tests/test_parser.py::TestDefaults::test_gpus_default` | `qjob-core::directive::tests::defaults::gpus_default` |  |
| `tests/test_parser.py::TestDefaults::test_mem_mb_default` | `qjob-core::directive::tests::defaults::mem_mb_default` |  |
| `tests/test_parser.py::TestDefaults::test_priority_default` | `qjob-core::directive::tests::defaults::priority_default` |  |
| `tests/test_parser.py::TestDefaults::test_walltime_default_is_none` | `qjob-core::directive::tests::defaults::walltime_default_is_none` |  |
| `tests/test_parser.py::TestDefaults::test_name_default_is_none` | `qjob-core::directive::tests::defaults::name_default_is_none` |  |
| `tests/test_parser.py::TestDefaults::test_env_keys_default_is_empty` | `qjob-core::directive::tests::defaults::env_keys_default_is_empty` |  |
| `tests/test_parser.py::TestMemParsing::test_megabytes` | `qjob-core::directive::tests::mem_parsing::megabytes` |  |
| `tests/test_parser.py::TestMemParsing::test_gigabytes` | `qjob-core::directive::tests::mem_parsing::gigabytes` |  |
| `tests/test_parser.py::TestMemParsing::test_gigabytes_decimal` | `qjob-core::directive::tests::mem_parsing::gigabytes_decimal` |  |
| `tests/test_parser.py::TestMemParsing::test_kilobytes` | `qjob-core::directive::tests::mem_parsing::kilobytes` |  |
| `tests/test_parser.py::TestMemParsing::test_terabytes` | `qjob-core::directive::tests::mem_parsing::terabytes` |  |
| `tests/test_parser.py::TestMemParsing::test_case_insensitive` | `qjob-core::directive::tests::mem_parsing::case_insensitive` |  |
| `tests/test_parser.py::TestMemParsing::test_with_b_suffix` | `qjob-core::directive::tests::mem_parsing::with_b_suffix` |  |
| `tests/test_parser.py::TestDirectiveBlockBoundary::test_stops_at_non_comment_line` | `qjob-core::directive::tests::directive_block_boundary::stops_at_non_comment_line` |  |
| `tests/test_parser.py::TestDirectiveBlockBoundary::test_stops_at_blank_line` | `qjob-core::directive::tests::directive_block_boundary::stops_at_blank_line` |  |
| `tests/test_parser.py::TestDirectiveBlockBoundary::test_shebang_is_skipped` | `qjob-core::directive::tests::directive_block_boundary::shebang_is_skipped` |  |
| `tests/test_parser.py::TestDirectiveBlockBoundary::test_non_qjob_comments_are_ignored` | `qjob-core::directive::tests::directive_block_boundary::non_qjob_comments_are_ignored` |  |
| `tests/test_parser.py::TestFileErrors::test_missing_file` | `qjob-core::directive::tests::file_errors::missing_file` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestFileErrors::test_path_as_string` | `qjob-core::directive::tests::file_errors::path_as_string` | Rust takes `&Path` only; the test checks a script path parses |
| `tests/test_parser.py::TestInvalidValues::test_cpus_zero` | `qjob-core::directive::tests::invalid_values::cpus_zero` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_cpus_negative` | `qjob-core::directive::tests::invalid_values::cpus_negative` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_cpus_non_integer` | `qjob-core::directive::tests::invalid_values::cpus_non_integer` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_gpus_negative` | `qjob-core::directive::tests::invalid_values::gpus_negative` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_mem_unknown_unit` | `qjob-core::directive::tests::invalid_values::mem_unknown_unit` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_mem_empty_string` | `qjob-core::directive::tests::invalid_values::mem_empty_string` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_walltime_bad_format` | `qjob-core::directive::tests::invalid_values::walltime_bad_format` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_walltime_invalid_minutes` | `qjob-core::directive::tests::invalid_values::walltime_invalid_minutes` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_walltime_invalid_seconds` | `qjob-core::directive::tests::invalid_values::walltime_invalid_seconds` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_priority_out_of_range` | `qjob-core::directive::tests::invalid_values::priority_out_of_range` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_priority_negative` | `qjob-core::directive::tests::invalid_values::priority_negative` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_priority_unknown_word` | `qjob-core::directive::tests::invalid_values::priority_unknown_word` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_unknown_directive` | `qjob-core::directive::tests::invalid_values::unknown_directive` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_directive_missing_value` | `qjob-core::directive::tests::invalid_values::directive_missing_value` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestInvalidValues::test_bare_token_without_dashes` | `qjob-core::directive::tests::invalid_values::bare_token_without_dashes` | asserts the full Python message, not only a substring |
| `tests/test_parser.py::TestOverrides::test_override_beats_script_directive` | `qjob-core::directive::tests::overrides::override_beats_script_directive` |  |
| `tests/test_parser.py::TestOverrides::test_override_without_script_directives` | `qjob-core::directive::tests::overrides::override_without_script_directives` |  |
| `tests/test_parser.py::TestOverrides::test_script_directive_kept_when_not_overridden` | `qjob-core::directive::tests::overrides::script_directive_kept_when_not_overridden` |  |
| `tests/test_parser.py::TestOverrides::test_invalid_override_value` | `qjob-core::directive::tests::overrides::invalid_override_value` |  |
| `tests/test_parser.py::TestOverrides::test_unknown_override_key` | `qjob-core::directive::tests::overrides::unknown_override_key` |  |
| `tests/test_parser.py::TestReturnType::test_returns_job_directives` | `qjob-core::directive::tests::return_type::returns_job_directives` | Type-level in Rust; asserts the parsed value equals the defaults |
| `tests/test_gpu_blocks.py::TestContiguousRuns::test_empty_input_gives_no_runs` | `qjob-core::gpu_blocks::tests::contiguous_runs_tests::empty_input_gives_no_runs` |  |
| `tests/test_gpu_blocks.py::TestContiguousRuns::test_unsorted_input_with_duplicate_is_normalised` | `qjob-core::gpu_blocks::tests::contiguous_runs_tests::unsorted_input_with_duplicate_is_normalised` |  |
| `tests/test_gpu_blocks.py::TestContiguousRuns::test_isolated_ids_form_single_element_runs` | `qjob-core::gpu_blocks::tests::contiguous_runs_tests::isolated_ids_form_single_element_runs` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_zero_count_returns_empty_list` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::zero_count_returns_empty` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_negative_count_returns_empty_list` | (not ported) | The count is a `usize`, so a negative count cannot be expressed |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_zero_count_with_no_free_ids_returns_empty_list` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::zero_count_with_no_free_ids_returns_empty` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_no_free_ids_returns_none` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::no_free_ids_returns_none` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_block_starts_at_beginning_of_run` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::block_starts_at_beginning_of_run` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_prefers_shortest_run_that_fits` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::prefers_shortest_run_that_fits` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_single_gpu_prefers_isolated_gpu` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::single_gpu_prefers_isolated_gpu` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_single_gpu_prefers_isolated_gpu_over_lowest_id` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::single_gpu_prefers_isolated_gpu_over_lowest_id` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_equal_length_runs_pick_lowest_starting_id` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::equal_length_runs_pick_lowest_starting_id` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_unsorted_input_returns_ascending_block` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::unsorted_input_returns_ascending_block` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_no_run_long_enough_returns_none` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::no_run_long_enough_returns_none` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_count_exceeding_free_ids_returns_none` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::count_exceeding_free_ids_returns_none` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_duplicate_and_unsorted_input` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::duplicate_and_unsorted_input` |  |
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_accepts_set` | `qjob-core::gpu_blocks::tests::find_contiguous_block_tests::accepts_set` |  |
| `tests/test_gpu_blocks.py::TestMaxContiguousRun::test_empty_input_gives_zero` | `qjob-core::gpu_blocks::tests::max_contiguous_run_tests::empty_input_gives_zero` |  |
| `tests/test_gpu_blocks.py::TestMaxContiguousRun::test_isolated_ids_give_one` | `qjob-core::gpu_blocks::tests::max_contiguous_run_tests::isolated_ids_give_one` |  |
| `tests/test_gpu_blocks.py::TestMaxContiguousRun::test_longest_run_wins` | `qjob-core::gpu_blocks::tests::max_contiguous_run_tests::longest_run_wins` |  |
| `tests/test_gpu_blocks.py::TestExhaustiveSubsets::test_block_found_exactly_when_a_long_enough_run_exists` | `qjob-core::gpu_blocks::tests::exhaustive_subsets::block_found_exactly_when_a_long_enough_run_exists` | Subsets of 0-7 instead of 0-5 |
| `tests/test_gpu_blocks.py::TestExhaustiveSubsets::test_found_block_is_consecutive_free_ids_of_requested_length` | `qjob-core::gpu_blocks::tests::exhaustive_subsets::found_block_is_consecutive_free_ids_of_requested_length` | Subsets of 0-7 instead of 0-5 |
| `tests/test_models_database.py::TestJobFromDirectives::test_user_is_set` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `username` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_name_is_set` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `name` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_script_path_is_set` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `script_path` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_req_cpus` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `req_cpus` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_req_gpus` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `req_gpus` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_req_mem_mb` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `req_mem_mb` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_walltime_sec` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `walltime_sec` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_priority` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `priority` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_workdir` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts `workdir` on the inserted and the fetched row; Job::from_directives has no Rust counterpart (the daemon builds a NewJob) |
| `tests/test_models_database.py::TestJobFromDirectives::test_initial_status_is_queued` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts status is Queued on the inserted and the fetched row |
| `tests/test_models_database.py::TestJobFromDirectives::test_runtime_fields_are_none` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Asserts started_at, finished_at, exit_code, peak_mem_mb and fail_reason are None and the assignments are empty; there is no pid column |
| `tests/test_models_database.py::TestJobFromDirectives::test_name_none_when_directive_omitted` | `qjob-db/tests/queries.rs::insert_job_keeps_optional_fields_empty` | Asserts name is None when none is given |
| `tests/test_models_database.py::TestJobFromDirectives::test_walltime_none_when_directive_omitted` | `qjob-db/tests/queries.rs::insert_job_keeps_optional_fields_empty` | Asserts walltime_sec is None when none is given |
| `tests/test_models_database.py::TestJobId::test_id_is_assigned` | `qjob-core::job::tests::job_id::is_twelve_hex_digits` | Tests JobId::generate; Job::from_directives comes with the DB types |
| `tests/test_models_database.py::TestJobId::test_ids_are_unique` | `qjob-core::job::tests::job_id::ids_are_unique` |  |
| `tests/test_models_database.py::TestJobStatus::test_queued_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_running_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_done_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_failed_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_cancelled_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestInitDb::test_returns_engine` | (not ported) | No global engine; `connect` returns a pool and `connect_accepts_the_raw_url` exercises it |
| `tests/test_models_database.py::TestInitDb::test_jobs_table_exists` | `qjob-db/tests/schema.rs::jobs_table_has_defaults_and_constraints` | Inserts into `qjob.jobs`, checks the column defaults and the CHECK constraints (id, status, fail_reason) |
| `tests/test_models_database.py::TestInitDb::test_resources_table_exists` | `qjob-db/tests/schema.rs::migrate_creates_schema_and_default_row` | Reads `qjob.resources` |
| `tests/test_models_database.py::TestInitDb::test_reinit_with_same_url_is_idempotent` | `qjob-db/tests/schema.rs::migrate_creates_schema_and_default_row` | Idempotence is that of running `migrate` twice |
| `tests/test_models_database.py::TestInitDb::test_reinit_with_different_url_raises` | (not ported) | No process-wide init state to protect; each `connect` call returns an independent pool |
| `tests/test_models_database.py::TestInitDb::test_default_engine_uses_null_pool` | (not ported) | SQLAlchemy pool-class mechanics; the Rust port always uses a pool |
| `tests/test_models_database.py::TestInitDb::test_pool_can_be_enabled_explicitly` | (not ported) | `QJOB_DB_POOL_ENABLED` and `QJOB_DB_MAX_OVERFLOW` are accepted and ignored; the size limit is passed to `connect` |
| `tests/test_models_database.py::TestInitDb::test_invalid_pool_size_raises` | `qjob::cmd::admin::daemon::tests::configuration_errors_name_the_setting` | `QJOB_DB_POOL_SIZE` must be a positive integer; the error names the setting |
| `tests/test_models_database.py::TestGetEngine::test_raises_before_init` | (not ported) | No global engine; a pool cannot be used before it exists |
| `tests/test_models_database.py::TestGetSession::test_add_and_retrieve_job` | `qjob-db/tests/queries.rs::insert_job_round_trips_all_fields` | Rust passes an executor, not a session; the insert and fetch queries carry the check |
| `tests/test_models_database.py::TestGetSession::test_update_job_status` | `qjob-db/tests/queries.rs::mark_running_stores_assignment_in_order_once` | Status transitions are explicit queries, not attribute writes on a session object |
| `tests/test_models_database.py::TestGetSession::test_rollback_on_exception` | (not ported) | SQLAlchemy session mechanics; transaction rollback is sqlx's drop behaviour |
| `tests/test_models_database.py::TestGetSession::test_multiple_jobs_queryable` | `qjob-db/tests/queries.rs::list_jobs_filters_and_total` | Rust passes an executor, not a session; the listing query carries the check |
| `tests/test_models_database.py::TestGetSession::test_raises_before_init` | (not ported) | No global session factory |
| `tests/test_models_database.py::TestDefaultResource::test_default_resource_row_exists` | `qjob-db/tests/schema.rs::migrate_creates_schema_and_default_row` | The migration inserts the single row |
| `tests/test_models_database.py::TestDefaultResource::test_default_resource_values` | `qjob-db/tests/schema.rs::migrate_creates_schema_and_default_row` | Asserts the exact defaults (1 CPU, no GPUs, 1024 MB); `resources_stays_a_single_row` covers the one-row constraint |
| `tests/test_models_database.py::TestDefaultResource::test_resource_is_updatable` | `qjob-db/tests/queries.rs::update_resources_round_trips_and_keeps_gpu_order` |  |
| `tests/test_scheduling.py::TestEffectivePriority::test_returns_base_priority_when_no_wait` | `qjob-core::schedule::tests::effective_priority_tests::returns_base_priority_when_no_wait` | Exact value; the clock is fixed |
| `tests/test_scheduling.py::TestEffectivePriority::test_priority_increases_with_wait_time` | `qjob-core::schedule::tests::effective_priority_tests::priority_increases_with_wait_time` | Asserts the exact 55.0 instead of > 50 |
| `tests/test_scheduling.py::TestEffectivePriority::test_priority_capped_at_100` | `qjob-core::schedule::tests::effective_priority_tests::priority_capped_at_100` |  |
| `tests/test_scheduling.py::TestEffectivePriority::test_higher_aging_factor_gives_higher_priority` | `qjob-core::schedule::tests::effective_priority_tests::higher_aging_factor_gives_higher_priority` |  |
| `tests/test_scheduling.py::TestEffectivePriority::test_db_priority_not_mutated` | (not ported) | `effective_priority` takes the base priority by value and `plan` borrows its input immutably, so nothing can be written back |
| `tests/test_scheduling.py::TestEffectivePriority::test_linear_growth_not_quadratic` | `qjob-core::schedule::tests::effective_priority_tests::linear_growth_not_quadratic` | Asserts the exact 5.0 and 10.0 |
| `tests/test_scheduling.py::TestEffectivePriority::test_multiple_calls_do_not_compound` | `qjob-core::schedule::tests::effective_priority_tests::multiple_calls_do_not_compound` |  |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_returns_none_when_no_running_jobs` | `qjob-core::schedule::tests::estimate_reservation_window::returns_none_when_no_running_jobs` | Calls the private `reservation_window` directly, as the Python test does |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_returns_none_when_running_jobs_have_no_walltime` | `qjob-core::schedule::tests::estimate_reservation_window::returns_none_when_running_jobs_have_no_walltime` | The head asks for the node's 4 CPUs instead of 8, so it stays satisfiable |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_returns_remaining_walltime_of_blocking_job` | `qjob-core::schedule::tests::estimate_reservation_window::returns_remaining_walltime_of_blocking_job` | Exact 3000 s; the clock is fixed |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_uses_earliest_sufficient_release` | `qjob-core::schedule::tests::estimate_reservation_window::uses_earliest_sufficient_release` |  |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_cancelling_job_counts_as_immediate_release` | `qjob-core::schedule::tests::estimate_reservation_window::cancelling_job_counts_as_immediate_release` |  |
| `tests/test_scheduling.py::TestEstimateReservationWindow::test_unstarted_running_job_counts_with_full_walltime` | `qjob-core::schedule::tests::estimate_reservation_window::unstarted_running_job_counts_with_full_walltime` |  |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_job_with_walltime_within_window_is_selected` | `qjob-core::schedule::tests::find_backfill_jobs::job_with_walltime_within_window_is_selected` | Through `plan`, behind a head blocked for 1000 s; `walltime_at_window_margin_is_selected` adds the 900 s boundary |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_job_without_walltime_is_excluded` | `qjob-core::schedule::tests::find_backfill_jobs::job_without_walltime_is_excluded` | Through `plan`, behind a head blocked for 1000 s |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_job_exceeding_window_is_excluded` | `qjob-core::schedule::tests::find_backfill_jobs::job_exceeding_window_is_excluded` | Through `plan`, behind a head blocked for 1000 s |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_already_launched_job_is_excluded` | `qjob-core::schedule::tests::properties::starts_fit_free_resources` | No launched-ID set: backfill candidates come only from behind the blocked head, which has not started; the property checks that no job starts twice |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_slots_remaining_limits_results` | `qjob-core::schedule::tests::find_backfill_jobs::slots_remaining_limits_results` | Through `plan`, behind a head blocked for 1000 s; the free worker slots limit the backfill |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_multiple_eligible_jobs_all_selected` | `qjob-core::schedule::tests::find_backfill_jobs::multiple_eligible_jobs_all_selected` | Through `plan`, behind a head blocked for 1000 s |
| `tests/test_scheduling.py::TestFindBackfillJobs::test_find_backfill_jobs_without_slot_limit` | `qjob-core::schedule::tests::find_backfill_jobs::find_backfill_jobs_without_slot_limit` | Through `plan`, behind a head blocked for 1000 s |
| `tests/test_scheduling.py::TestTickAllocation::test_same_tick_cpu_allocations_are_disjoint` | `qjob-core::schedule::tests::tick_allocation::same_tick_cpu_allocations_are_disjoint` | Asserts the exact IDs |
| `tests/test_scheduling.py::TestTickAllocation::test_same_tick_gpu_allocations_are_disjoint` | `qjob-core::schedule::tests::tick_allocation::same_tick_gpu_allocations_are_disjoint` | Asserts the exact IDs |
| `tests/test_scheduling.py::TestTickAllocation::test_gpu_allocations_use_configured_device_ids` | `qjob-core::schedule::tests::tick_allocation::gpu_allocations_use_configured_device_ids` |  |
| `tests/test_scheduling.py::TestTickAllocation::test_launched_job_is_marked_running_in_scheduler_transaction` | `qjob-core::schedule::tests::tick_allocation::launched_job_is_in_starts` | `plan` lists the start; marking the job `running` in the transaction belongs to a later engine task |
| `tests/test_scheduling.py::TestTickAllocation::test_running_reservation_prevents_second_tick_relaunch` | `qjob-core::schedule::tests::tick_allocation::running_reservation_prevents_second_tick_relaunch` | The second plan gets the job in `running`; its CPU is not handed to the next queued job |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_multi_gpu_job_gets_contiguous_block_when_fragmented` | `qjob-core::schedule::tests::contiguous_gpu_allocation::multi_gpu_job_gets_contiguous_block_when_fragmented` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_multi_gpu_job_waits_without_contiguous_block` | `qjob-core::schedule::tests::contiguous_gpu_allocation::multi_gpu_job_waits_without_contiguous_block` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_stale_free_set_regression` | `qjob-core::schedule::tests::contiguous_gpu_allocation::stale_free_set_regression` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_same_tick_double_gpu_jobs_get_disjoint_blocks` | `qjob-core::schedule::tests::contiguous_gpu_allocation::same_tick_double_gpu_jobs_get_disjoint_blocks` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_cancelling_job_gpus_are_occupied` | `qjob-core::schedule::tests::contiguous_gpu_allocation::cancelling_job_gpus_are_occupied` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_cpu_only_job_starts_when_all_gpus_busy` | `qjob-core::schedule::tests::contiguous_gpu_allocation::cpu_only_job_starts_when_all_gpus_busy` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_single_gpu_job_prefers_isolated_gpu` | `qjob-core::schedule::tests::contiguous_gpu_allocation::single_gpu_job_prefers_isolated_gpu` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_unsorted_configured_ids` | `qjob-core::schedule::tests::contiguous_gpu_allocation::unsorted_configured_ids` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_failed_launch_keeps_block_reserved_for_rest_of_tick` | `qjob-daemon/tests/tick.rs::failed_launch_does_not_stop_the_others` | Every start of a pass is recorded before the commit and launched after it: a job of an unknown user is recorded `failed` (`spawn`) on GPU 0, and the next job of the same pass still starts on GPU 1 |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_counters_must_also_fit` | (not ported) | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Usage is derived from `running`, so no counter can disagree with the free IDs |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_backfill_jobs_get_disjoint_contiguous_blocks` | `qjob-core::schedule::tests::contiguous_gpu_allocation::backfill_jobs_get_disjoint_contiguous_blocks` |  |
| `tests/test_scheduling.py::TestContiguousGpuAllocation::test_same_tick_launch_shortens_the_backfill_window` | `qjob-core::schedule::tests::contiguous_gpu_allocation::same_tick_launch_shortens_the_backfill_window` |  |
| `tests/test_scheduling.py::TestUnsatisfiableJobs::test_unsatisfiable_gpu_job_is_skipped` | `qjob-core::schedule::tests::unsatisfiable_jobs::unsatisfiable_gpu_job_is_skipped` | Asserts `Plan::unsatisfiable` in both plans; `qjob-daemon/tests/tick.rs::unsatisfiable_job_is_skipped_once` asserts that three passes log one `Skipping job <id>` warning, in the Python wording with the largest block of consecutive GPU IDs |
| `tests/test_scheduling.py::TestUnsatisfiableJobs::test_skipped_job_runs_after_configuration_change` | `qjob-core::schedule::tests::unsatisfiable_jobs::skipped_job_runs_after_configuration_change` | Asserts `Plan::unsatisfiable`; `qjob-daemon/tests/tick.rs::unsatisfiable_job_is_skipped_once` asserts the warning count, one per job and resource configuration |
| `tests/test_scheduling.py::TestUnsatisfiableJobs::test_warning_repeats_when_job_becomes_unsatisfiable_again` | `qjob-core::schedule::tests::unsatisfiable_jobs::warning_repeats_when_job_becomes_unsatisfiable_again` | Asserts `is_satisfiable` across the three configurations; `qjob-daemon/tests/tick.rs::unsatisfiable_job_is_skipped_once` asserts that the warning comes again after the configuration changes |
| `tests/test_scheduling.py::TestUnsatisfiableJobs::test_unsatisfiable_cpu_and_memory_jobs_are_skipped` | `qjob-core::schedule::tests::unsatisfiable_jobs::unsatisfiable_cpu_and_memory_jobs_are_skipped` |  |
| `tests/test_scheduling.py::TestUnsatisfiableJobs::test_total_gpus_column_mismatch_is_unsatisfiable` | `qjob-core::schedule::tests::unsatisfiable_jobs::more_gpus_than_configured_is_unsatisfiable` | `Limits` has no GPU count that could disagree with `gpu_ids`; the test asks for more GPUs than are configured |
| `tests/test_scheduling.py::TestBackfillWithGpuBlocks::test_backfill_respects_contiguity_and_window` | `qjob-core::schedule::tests::backfill_with_gpu_blocks::backfill_respects_contiguity_and_window` |  |
| `tests/test_scheduling.py::TestBackfillWithGpuBlocks::test_no_backfill_when_reservation_unknown` | `qjob-core::schedule::tests::backfill_with_gpu_blocks::no_backfill_when_reservation_unknown` |  |
| `tests/test_scheduling.py::TestBackfillWithGpuBlocks::test_unfit_backfill_candidate_does_not_consume_slot` | `qjob-core::schedule::tests::backfill_with_gpu_blocks::unfit_backfill_candidate_does_not_consume_slot` |  |
| `tests/test_scheduling.py::TestBackfillWithGpuBlocks::test_backfill_stops_at_worker_slot_limit` | `qjob-core::schedule::tests::backfill_with_gpu_blocks::backfill_stops_at_worker_slot_limit` |  |
| `tests/test_scheduling.py::TestSchedulerAgingFactor::test_default_aging_factor` | `qjob-core::schedule::tests::scheduler_aging_factor::default_aging_factor` | Checks the `AGING_FACTOR` constant |
| `tests/test_scheduling.py::TestSchedulerAgingFactor::test_custom_aging_factor` | `qjob-core::schedule::tests::scheduler_aging_factor::custom_aging_factor` | Checks that `plan` orders by `PlanInput::aging_factor` |
| `tests/test_scheduling.py::TestAgingIntegration::test_aged_job_sorts_above_newer_high_priority_job` | `qjob-core::schedule::tests::aging_integration::aged_job_sorts_above_newer_high_priority_job` | Through `plan` with one CPU: the aged job starts |
| `tests/test_scheduling.py::TestAgingIntegration::test_base_priority_unchanged_after_sort` | (not ported) | As `test_db_priority_not_mutated`: `plan` borrows its input immutably |
| `tests/test_scheduling.py::TestEasyBackfillSingleReservation::test_breaks_at_first_blocked_head_when_reservation_unknown` | `qjob-core::schedule::tests::easy_backfill_single_reservation::breaks_at_first_blocked_head_when_reservation_unknown` | Asserts that nothing starts |
| `tests/test_scheduling.py::TestEasyBackfillSingleReservation::test_backfill_is_launched_when_head_has_estimable_window` | `qjob-core::schedule::tests::easy_backfill_single_reservation::backfill_is_launched_when_head_has_estimable_window` | Asserts the exact start |
| `tests/test_scheduler.py::TestResourcePoolProperties::test_free_cpus_initial` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolProperties::test_free_gpus_initial` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolProperties::test_free_mem_mb_initial` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolProperties::test_free_mem_mb_after_partial_use` | `qjob-core::schedule::tests::resource_usage::starts_only_when_every_resource_is_free` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Cases `fits_exactly` and `too_much_memory` |
| `tests/test_scheduler.py::TestResourcePoolFromRow::test_total_cpus` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolFromRow::test_all_cpus_free_initially` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolFromRow::test_all_gpus_free_initially` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestResourcePoolFromRow::test_configured_gpu_ids_free_initially` | `qjob-core::schedule::tests::tick_allocation::gpu_allocations_use_configured_device_ids` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestCanFit::test_fits_when_resources_sufficient` | `qjob-core::schedule::tests::resource_usage::starts_only_when_every_resource_is_free` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Case `fits_exactly` |
| `tests/test_scheduler.py::TestCanFit::test_does_not_fit_insufficient_cpus` | `qjob-core::schedule::tests::resource_usage::starts_only_when_every_resource_is_free` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Case `too_many_cpus` |
| `tests/test_scheduler.py::TestCanFit::test_does_not_fit_insufficient_gpus` | `qjob-core::schedule::tests::resource_usage::starts_only_when_every_resource_is_free` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Case `too_many_gpus` |
| `tests/test_scheduler.py::TestCanFit::test_does_not_fit_insufficient_memory` | `qjob-core::schedule::tests::resource_usage::starts_only_when_every_resource_is_free` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. Case `too_much_memory` |
| `tests/test_scheduler.py::TestCanFit::test_fits_exact_match` | `qjob-core::schedule::tests::resource_usage::idle_node_offers_all_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestCanFit::test_does_not_fit_when_pool_exhausted` | `qjob-core::schedule::tests::resource_usage::same_plan_starts_use_up_cpus` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_returns_correct_cpu_ids` | `qjob-core::schedule::tests::tick_allocation::same_tick_cpu_allocations_are_disjoint` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_returns_correct_gpu_ids` | `qjob-core::schedule::tests::tick_allocation::same_tick_gpu_allocations_are_disjoint` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_reduces_free_cpus` | `qjob-core::schedule::tests::resource_usage::same_plan_starts_use_up_cpus` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_reduces_free_mem` | `qjob-core::schedule::tests::resource_usage::same_plan_starts_use_up_memory` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_sequential_allocations_return_different_ids` | `qjob-core::schedule::tests::tick_allocation::same_tick_cpu_allocations_are_disjoint` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestAllocate::test_raises_when_insufficient_resources` | `qjob-core::schedule::tests::unsatisfiable_jobs::unsatisfiable_cpu_and_memory_jobs_are_skipped` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. `plan` has no error path; a job larger than the node is reported in `unsatisfiable` |
| `tests/test_scheduler.py::TestRelease::test_cpu_ids_restored_after_release` | `qjob-core::schedule::tests::resource_usage::finished_job_frees_its_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestRelease::test_gpu_ids_restored_after_release` | `qjob-core::schedule::tests::resource_usage::finished_job_frees_its_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestRelease::test_memory_restored_after_release` | `qjob-core::schedule::tests::resource_usage::finished_job_frees_its_resources` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestRelease::test_release_noop_when_assigned_fields_none` | (not ported) | The usage counters are gone; the `plan` and `place` tests cover the behaviour. There is no release step that could run twice |
| `tests/test_scheduler.py::TestRelease::test_free_ids_sorted_after_release` | `qjob-core::schedule::tests::resource_usage::running_job_ids_are_not_offered` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. The running job lists its CPUs out of order; the start gets ascending IDs |
| `tests/test_scheduler.py::TestSyncFromDb::test_total_cpus_updated` | `qjob-core::schedule::tests::unsatisfiable_jobs::skipped_job_runs_after_configuration_change` | The usage counters are gone; the `plan` and `place` tests cover the behaviour. `plan` reads `Limits` on every call |
| `tests/test_scheduler.py::TestSyncFromDb::test_running_jobs_excluded_from_free_ids` | `qjob-core::schedule::tests::resource_usage::running_job_ids_are_not_offered` | The usage counters are gone; the `plan` and `place` tests cover the behaviour |
| `tests/test_scheduler.py::TestFetchQueuedOrdering::test_higher_priority_first` | `qjob-core::schedule::tests::fetch_queued_ordering::higher_priority_first` | Through `plan` with one CPU |
| `tests/test_scheduler.py::TestFetchQueuedOrdering::test_same_priority_earlier_submission_first` | `qjob-core::schedule::tests::fetch_queued_ordering::same_priority_earlier_submission_first` | Aging factor 0, so only the submission time differs; `equal_effective_priority_and_submission_falls_back_to_base_priority` covers the next tiebreak |
| `tests/test_scheduler.py::TestFetchQueuedOrdering::test_only_queued_jobs_returned` | `qjob-db/tests/queries.rs::queued_jobs_returns_only_queued_oldest_first` | `plan` receives queued jobs as their own slice; the test asserts the `queued_jobs` query returns only queued jobs, oldest first |
| `tests/test_scheduler.py::TestCountRunning::test_counts_running_job` | `qjob-db/tests/queries.rs::active_jobs_returns_running_and_cancelling_only` | There is no count function; the engine counts the rows of active_jobs, and the test asserts a running job is returned |
| `tests/test_scheduler.py::TestCountRunning::test_counts_cancelling_job` | `qjob-db/tests/queries.rs::active_jobs_returns_running_and_cancelling_only` | Asserts a cancelling job is returned by active_jobs |
| `tests/test_scheduler.py::TestCountRunning::test_does_not_count_queued_job` | `qjob-db/tests/queries.rs::active_jobs_ignores_queued_jobs_added_later` | Asserts adding a queued job leaves active_jobs unchanged |
| `tests/test_scheduler.py::TestRecoverInterruptedJobs::test_orphaned_jobs_set_to_failed` | `qjob-daemon/tests/reconcile.rs::missing_supervisor_is_lost` | Marking every interrupted job failed became reconciliation: a running job without supervisor and result becomes `failed` (`lost`), while `still_running_is_reattached` keeps a job whose supervisor lives and `finished_while_down` records the result it left |
| `tests/test_scheduler.py::TestRecoverInterruptedJobs::test_orphaned_jobs_release_resources_in_db` | `qjob-daemon/tests/reconcile.rs::missing_supervisor_is_lost` | Reconciliation replaces marking everything failed. No counters: the test asserts that `active_jobs` is empty afterwards; `populated_cgroup_keeps_the_job_active` keeps the resources while the job's processes cannot be stopped |
| `tests/test_scheduler.py::TestRecoverInterruptedJobs::test_cancelling_orphan_set_to_failed` | `qjob-daemon/tests/reconcile.rs::cancelling_and_missing_is_cancelled` | Reconciliation replaces marking everything failed. A cancelling job without supervisor becomes `cancelled` instead of `failed` (design §7.5); `cancelling_and_alive_gets_sigterm` covers a live supervisor |
| `tests/test_scheduler.py::TestRecoverInterruptedJobs::test_cancelling_orphan_releases_resources` | `qjob-daemon/tests/reconcile.rs::cancelling_and_missing_is_cancelled` | Reconciliation replaces marking everything failed. No counters: the test asserts that `active_jobs` is empty afterwards |
| `tests/test_scheduler.py::TestSchedulerStartStop::test_stop_halts_loop` | `qjob-cli/tests/e2e.rs::sigterm_stops_the_daemon_cleanly` | The daemon started with `qjob admin daemon` exits 0 on SIGTERM and frees the lock; `daemon_notifies_systemd` checks `READY=1` and `STOPPING=1`, and `qjob-daemon/tests/tick.rs::timer_ticks_until_shutdown` that the periodic passes end on `Shutdown`. Python's `start()` also takes the advisory lock, creates the resource row and reconciles: `e2e.rs::second_daemon_is_refused` and `qjob-daemon/tests/serve.rs::held_lock_is_reported` cover the lock, `survive.rs::job_survives_graceful_restart` the start-up reconciliation; the migration creates the resource row |
| `tests/test_runner.py::TestRunJobEndToEnd::test_successful_job_becomes_done` | `qjob-cli/tests/e2e.rs::job_runs_to_completion` | A job submitted to the daemon ends `done` with exit code 0, `started_at` and `finished_at`; `supervise.rs::success` checks `result.json`. The job row has no PID: the supervisor records it in `supervisor.json` |
| `tests/test_runner.py::TestRunJobEndToEnd::test_failing_job_becomes_failed` | `qjob-cli/tests/e2e.rs::failing_job` | Exit 7 instead of 1: `failed`, exit code 7, no `fail_reason`; `supervise.rs::nonzero_exit` at the supervisor level |
| `tests/test_runner.py::TestRunJobEndToEnd::test_stdout_is_captured` | `qjob-cli/tests/e2e.rs::job_runs_to_completion` | The stored `log_stdout` is `<script>.<id>.stdout.log` and `qjob log` prints the output; `supervise.rs::success` checks the file content |
| `tests/test_runner.py::TestRunJobEndToEnd::test_stderr_is_captured` | `qjob-cli/tests/supervise.rs::stderr_is_captured` | Asserts the stderr content; `e2e.rs::job_runs_to_completion` asserts the stored `log_stderr`, `<script>.<id>.stderr.log` |
| `tests/test_runner.py::TestRunJobEndToEnd::test_walltime_exceeded_becomes_failed` | `qjob-cli/tests/e2e.rs::walltime_exceeded` | `failed` with `fail_reason` `walltime`; `supervise.rs::walltime` asserts exit code -15 and `sigterm_is_escalated` covers a job that ignores SIGTERM |
| `tests/test_runner.py::TestRunJobEndToEnd::test_resources_released_after_completion` | `qjob-cli/tests/e2e.rs::queue_drains_in_priority_order` | No resource pool: usage is derived from active jobs. Each job there needs all 4 CPUs, so the next starts only once the previous one's are released; `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` asserts that `active_jobs` is empty once the end is recorded |
| `tests/test_runner.py::TestRunJobEndToEnd::test_env_vars_available_in_script` | `qjob-cli/tests/supervise.rs::success` | The script sees the environment given in `spec.json`; `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` asserts that the daemon puts `QJOB_JOB_ID` and the rest there |
| `tests/test_runner.py::TestRunJobEndToEnd::test_job_runs_in_configured_workdir` | `qjob-cli/tests/supervise.rs::runs_in_workdir` | The working directory differs from the script's directory; `qjob-daemon/tests/engine.rs::paths_from_the_row_and_a_path_only_supervisor` asserts that the daemon passes the submitted one on |
| `tests/test_runner.py::TestRunJobEndToEnd::test_shutdown_active_jobs_terminates_running_process` | `qjob-cli/tests/survive.rs::daemon_stop_does_not_signal_jobs` | Changed: stopping the daemon leaves jobs running (§7.1), so a job that traps SIGTERM gets none and completes; `supervise.rs::terminated_from_outside` asserts that SIGTERM to the supervisor stops the job with reason `terminated` |
| `tests/test_api.py::TestHealth::test_returns_ok` | `qjob-daemon/tests/foundation.rs::health_returns_ok` |  |
| `tests/test_runner.py::TestBuildEnv::test_cuda_visible_devices_set_from_gpus` | `qjob-daemon::jobenv::tests::build_env::cuda_visible_devices_set_from_gpus` | Takes the GPU list as a slice instead of the job's JSON column |
| `tests/test_runner.py::TestBuildEnv::test_cuda_visible_devices_empty_when_no_gpus` | `qjob-daemon::jobenv::tests::build_env::cuda_visible_devices_empty_when_no_gpus` |  |
| `tests/test_runner.py::TestBuildEnv::test_cuda_device_order_defaults_to_pci_bus_id` | `qjob-daemon::jobenv::tests::build_env::cuda_device_order_defaults_to_pci_bus_id` | The daemon environment is the `base` argument |
| `tests/test_runner.py::TestBuildEnv::test_cuda_device_order_set_by_the_daemon_is_kept` | `qjob-daemon::jobenv::tests::build_env::cuda_device_order_set_by_the_daemon_is_kept` |  |
| `tests/test_runner.py::TestBuildEnv::test_qjob_job_id_set` | `qjob-daemon::jobenv::tests::build_env::qjob_metadata_is_set` | One test asserts `QJOB_JOB_ID`, `QJOB_USER` and `QJOB_JOB_NAME` |
| `tests/test_runner.py::TestBuildEnv::test_qjob_user_set` | `qjob-daemon::jobenv::tests::build_env::qjob_metadata_is_set` | Same test as `test_qjob_job_id_set` |
| `tests/test_runner.py::TestBuildEnv::test_inherits_existing_env` | `qjob-daemon::jobenv::tests::build_env::inherits_existing_env` |  |
| `tests/test_runner.py::TestBuildEnv::test_home_is_the_job_user_home` | `qjob-daemon::jobenv::tests::build_env::user_identity_replaces_daemon_identity` | The same test asserts `HOME`, `USER`, `LOGNAME` and `SHELL` against a made-up `UserInfo` |
| `tests/test_runner.py::TestBuildEnv::test_user_identity_replaces_daemon_identity` | `qjob-daemon::jobenv::tests::build_env::user_identity_replaces_daemon_identity` |  |
| `tests/test_runner.py::TestBuildEnv::test_path_is_not_inherited_from_the_daemon` | `qjob-daemon::jobenv::tests::build_env::path_is_not_inherited_from_the_daemon` | `build` takes the resolved `PATH` as an argument and sets it |
| `tests/test_runner.py::TestBuildEnv::test_qjob_job_path_overrides_the_resolved_path` | `qjob-daemon::jobenv::tests::user_path::qjob_job_path_overrides_the_resolved_path` | `QJOB_JOB_PATH` is the `job_path` argument of `JobEnv::new` and is checked through `path_for` |
| `tests/test_runner.py::TestBuildEnv::test_daemon_only_variables_are_dropped` | `qjob-daemon::jobenv::tests::build_env::daemon_only_variables_are_dropped` | `session_variables_are_stripped` and `qjob_prefix_is_stripped` cover the added names and prefixes |
| `tests/test_runner.py::TestBuildEnv::test_unknown_user_keeps_the_daemon_environment` | `qjob-daemon::jobenv::tests::lookup::unknown_user_is_an_error` | An unknown user is an error instead of an environment that keeps the daemon's HOME and PATH |
| `tests/test_runner.py::TestUserPath::test_login_defs_path_is_read` | `qjob-daemon::jobenv::tests::user_path::login_defs_path_is_read` | Reads a fixture file instead of `/etc/login.defs` and asserts the value, including `ENV_SUPATH` for root |
| `tests/test_runner.py::TestUserPath::test_login_shell_path_matches_the_current_shell` | `qjob-daemon::jobenv::tests::user_path::probe_runs_login_shell_directly` | Python calls `runuser`/`su` when root; the Rust test starts a fake login shell directly (no `runuser`/`su`) and asserts its arguments, environment and working directory |
| `tests/test_runner.py::TestUserPath::test_user_bin_dirs_are_prepended_when_present` | `qjob-daemon::jobenv::tests::user_path::user_bin_dirs_are_prepended_when_present` |  |
| `tests/test_runner.py::TestUserPath::test_missing_user_bin_dirs_are_skipped` | `qjob-daemon::jobenv::tests::user_path::missing_user_bin_dirs_are_skipped` |  |
| `tests/test_runner.py::TestUserPath::test_existing_entries_are_not_duplicated` | `qjob-daemon::jobenv::tests::user_path::existing_entries_are_not_duplicated` |  |
| `tests/test_runner.py::TestUserPath::test_resolved_path_is_cached_per_user` | `qjob-daemon::jobenv::tests::user_path::probe_runs_login_shell_directly` | The second `path_for` call must not run the fake shell again; `failed_probes_fall_back_and_are_cached_briefly` covers failed probes |
| `tests/test_runner.py::TestLogPaths::test_stdout_log_is_next_to_script` | `qjob-daemon::jobenv::tests::log_paths::logs_are_next_to_the_script` | One test asserts both names |
| `tests/test_runner.py::TestLogPaths::test_stderr_log_is_next_to_script` | `qjob-daemon::jobenv::tests::log_paths::logs_are_next_to_the_script` | Same test as `test_stdout_log_is_next_to_script` |
| `tests/test_runner.py::TestDbTransitions::test_mark_running_sets_status` | `qjob-db/tests/queries.rs::mark_running_stores_assignment_in_order_once` | The scheduler marks the job running before the engine's `launch`; the query test asserts the status |
| `tests/test_runner.py::TestDbTransitions::test_mark_running_sets_pid` | (not ported) | No `pid` column: the engine holds the supervisor's pidfd, and `supervisor.json` records the PIDs |
| `tests/test_runner.py::TestDbTransitions::test_mark_running_sets_log_paths` | `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` | The engine does not write the log columns; it passes the row's paths, or `log_paths` when the row has none, to the supervisor in `spec.json`. `paths_from_the_row_and_a_path_only_supervisor` covers paths from the row |
| `tests/test_runner.py::TestDbTransitions::test_mark_running_sets_started_at` | `qjob-db/tests/queries.rs::mark_running_stores_assignment_in_order_once` | `mark_running` stores the given start time |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_done_on_exit_0` | `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` | Through a fake supervisor; `decide_follows_the_final_state_table::case_09_success` covers the rule |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_failed_on_nonzero_exit` | `qjob-daemon/tests/engine.rs::nonzero_becomes_failed` | `decide_follows_the_final_state_table::case_10_failure` covers the rule |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_sets_finished_at` | `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` | `finished_at` is the end time in `result.json` instead of the time of recording; `vanished_supervisor_is_lost` covers the current time when there is no result |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_releases_pool_resources` | `qjob-daemon/tests/engine.rs::exit_zero_becomes_done` | No resource pool: the test asserts that `active_jobs` is empty once the end is recorded |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_cancelling_sets_cancelled` | `qjob-daemon/tests/engine.rs::cancel_sends_sigterm` | Asserts `cancelled`, exit code -15 and `finished_at`; `decide_follows_the_final_state_table::case_01_cancelling_with_result` covers the rule |
| `tests/test_runner.py::TestDbTransitions::test_mark_finished_cancelled_preserves_cancelled` | `qjob-daemon/tests/engine.rs::job_finalised_elsewhere_is_left_alone` | The row is set to `cancelled` before the result is collected; it stays `cancelled` and the job directory is removed |
| `tests/test_runner.py::TestDbTransitions::test_mark_failed_sets_status` | `qjob-daemon/tests/engine.rs::unknown_user_is_spawn_failure` | Records `failed` with reason `spawn`; `unwritable_state_dir_is_spawn_failure` covers another start failure |
| `tests/test_runner.py::TestDbTransitions::test_mark_failed_releases_pool_resources` | `qjob-daemon/tests/engine.rs::unknown_user_is_spawn_failure` | No resource pool: the test asserts that `active_jobs` is empty after the failed start |
| `tests/test_api.py::TestSubmitJob::test_returns_201` | `qjob-daemon/tests/api_jobs.rs::submit_returns_201` |  |
| `tests/test_api.py::TestSubmitJob::test_response_contains_id` | `qjob-daemon/tests/api_jobs.rs::submit_returns_201` | Asserts `id` is present in the same test |
| `tests/test_api.py::TestSubmitJob::test_status_is_queued` | `qjob-daemon/tests/api_jobs.rs::submit_returns_201` | Asserts `status` is `queued` in the same test |
| `tests/test_api.py::TestSubmitJob::test_directives_are_reflected` | `qjob-daemon/tests/api_jobs.rs::submit_reflects_directives` | Resources are set through the database row |
| `tests/test_api.py::TestSubmitJob::test_workdir_is_stored` | `qjob-daemon/tests/api_jobs.rs::submit_stores_the_workdir` | The stored workdir is the canonical path |
| `tests/test_api.py::TestSubmitJob::test_default_workdir_is_script_parent` | `qjob-daemon/tests/api_jobs.rs::submit_defaults_the_workdir_to_the_script_parent` | Compares with the canonical parent |
| `tests/test_api.py::TestSubmitJob::test_missing_script_returns_404` | `qjob-daemon/tests/api_jobs.rs::submit_missing_script_returns_404` | Also asserts `detail` `Script not found: <path>` |
| `tests/test_api.py::TestSubmitJob::test_invalid_directive_returns_422` | `qjob-daemon/tests/api_jobs.rs::submit_invalid_directive_returns_422` | The message comes from `parse_script`; the test asserts the status and a non-empty `detail` |
| `tests/test_api.py::TestSubmitJob::test_overrides_take_precedence` | `qjob-daemon/tests/api_jobs.rs::submit_overrides_take_precedence` |  |
| `tests/test_api.py::TestSubmitJob::test_invalid_override_returns_422` | `qjob-daemon/tests/api_jobs.rs::submit_invalid_override_returns_422` | The message comes from `parse_script`; the test asserts the status |
| `tests/test_api.py::TestSubmitJob::test_gpus_exceeding_contiguous_block_returns_422` | `qjob-daemon/tests/api_jobs.rs::submit_gpus_exceeding_the_contiguous_block_returns_422` | Asserts the whole `detail` |
| `tests/test_api.py::TestSubmitJob::test_single_gpu_on_non_contiguous_ids_returns_201` | `qjob-daemon/tests/api_jobs.rs::submit_single_gpu_on_non_contiguous_ids_returns_201` |  |
| `tests/test_api.py::TestSubmitJob::test_gpus_fitting_a_contiguous_block_returns_201` | `qjob-daemon/tests/api_jobs.rs::submit_gpus_fitting_a_contiguous_block_returns_201` |  |
| `tests/test_api.py::TestSubmitJob::test_contiguity_check_ignores_configured_id_order` | `qjob-daemon/tests/api_jobs.rs::submit_contiguity_check_ignores_the_configured_order` |  |
| `tests/test_api.py::TestSubmitJob::test_overrides_exceeding_contiguous_block_returns_422` | `qjob-daemon/tests/api_jobs.rs::submit_overrides_exceeding_the_contiguous_block_returns_422` |  |
| `tests/test_api.py::TestSubmitJob::test_zero_gpus_on_non_contiguous_ids_returns_201` | `qjob-daemon/tests/api_jobs.rs::submit_zero_gpus_on_non_contiguous_ids_returns_201` |  |
| `tests/test_api.py::TestSubmitJob::test_empty_gpu_config_reports_range_error` | `qjob-daemon/tests/api_jobs.rs::submit_empty_gpu_config_reports_the_range_error` | Asserts the whole `detail` |
| `tests/test_api.py::TestListJobs::test_returns_200` | `qjob-daemon/tests/api_jobs.rs::list_empty_initially` |  |
| `tests/test_api.py::TestListJobs::test_empty_initially` | `qjob-daemon/tests/api_jobs.rs::list_empty_initially` |  |
| `tests/test_api.py::TestListJobs::test_returns_submitted_job` | `qjob-daemon/tests/api_jobs.rs::list_returns_a_submitted_job` |  |
| `tests/test_api.py::TestListJobs::test_filter_by_user` | `qjob-daemon/tests/api_jobs.rs::list_filter_by_user` | A non-admin's `user` is ignored; an admin's is applied (`list_shows_only_own_jobs_unless_all_users` covers `all_users`) |
| `tests/test_api.py::TestListJobs::test_filter_by_state` | `qjob-daemon/tests/api_jobs.rs::list_filter_by_state` |  |
| `tests/test_api.py::TestListJobs::test_filter_by_multiple_states` | `qjob-daemon/tests/api_jobs.rs::list_filter_by_multiple_states` |  |
| `tests/test_api.py::TestListJobs::test_invalid_state_returns_400` | `qjob-daemon/tests/api_jobs.rs::list_invalid_state_returns_400` | Asserts the whole `detail`; `list_malformed_state_filters_return_400` covers empty entries and duplicates |
| `tests/test_api.py::TestListJobs::test_filter_by_since` | `qjob-daemon/tests/api_jobs.rs::list_filter_by_since` | Also an explicit offset and an offset-less value (read as UTC); `list_unparsable_since_returns_422` covers bad values |
| `tests/test_api.py::TestListJobs::test_sort_by_priority` | `qjob-daemon/tests/api_jobs.rs::list_sort_by_priority` |  |
| `tests/test_api.py::TestListJobs::test_sort_by_user` | `qjob-daemon/tests/api_jobs.rs::list_sort_by_user` |  |
| `tests/test_api.py::TestListJobs::test_invalid_sort_returns_400` | `qjob-daemon/tests/api_jobs.rs::list_invalid_sort_returns_400` | Asserts the whole `detail` |
| `tests/test_api.py::TestListJobs::test_total_matches_jobs_length` | `qjob-daemon/tests/api_jobs.rs::list_total_matches_the_jobs` |  |
| `tests/test_api.py::TestListJobs::test_limit_restricts_returned_jobs_but_not_total` | `qjob-daemon/tests/api_jobs.rs::list_limit_restricts_the_jobs_but_not_the_total` |  |
| `tests/test_api.py::TestListJobs::test_offset_skips_matching_jobs` | `qjob-daemon/tests/api_jobs.rs::list_offset_skips_matching_jobs` | Asserts which jobs each page holds |
| `tests/test_api.py::TestListJobs::test_invalid_limit_returns_422` | `qjob-daemon/tests/api_jobs.rs::list_out_of_range_paging_returns_422` | Only the status is asserted; Pydantic worded the Python `detail` |
| `tests/test_api.py::TestListJobs::test_invalid_offset_returns_422` | `qjob-daemon/tests/api_jobs.rs::list_out_of_range_paging_returns_422` | Only the status is asserted; Pydantic worded the Python `detail` |
| `tests/test_api.py::TestGetJob::test_returns_200_for_existing_job` | `qjob-daemon/tests/api_jobs.rs::get_returns_the_job` |  |
| `tests/test_api.py::TestGetJob::test_returns_correct_id` | `qjob-daemon/tests/api_jobs.rs::get_returns_the_job` |  |
| `tests/test_api.py::TestGetJob::test_returns_404_for_unknown_id` | `qjob-daemon/tests/api_jobs.rs::get_unknown_id_returns_404` | Also asserts `detail`; the Python test used a UUID, which is not a valid job id here, and `get_malformed_id_is_an_unknown_job` asserts the same 404 for it |
| `tests/test_api.py::TestGetJob::test_all_fields_present` | `qjob-daemon/tests/api_jobs.rs::get_returns_the_job` | `response_has_new_fields` covers the added fields |
| `tests/test_api.py::TestCancelJob::test_cancels_queued_job` | `qjob-daemon/tests/api_jobs.rs::cancel_queued_job` | Also asserts `finished_at` and the `Wake` event |
| `tests/test_api.py::TestCancelJob::test_cancels_running_job_without_pid` | `qjob-daemon/tests/api_jobs.rs::cancel_running_notifies_the_engine` | A running job becomes `cancelling` and the engine is told; the daemon has no running job without a supervisor, so Python's immediate `cancelled` is not reproduced |
| `tests/test_api.py::TestCancelJob::test_cancels_running_job_with_pid_becomes_cancelling` | `qjob-daemon/tests/api_jobs.rs::cancel_running_notifies_the_engine` | Asserts `cancelling` and `Event::Cancel`; no signal is sent by the handler |
| `tests/test_api.py::TestCancelJob::test_returns_409_for_cancelling_job` | `qjob-daemon/tests/api_jobs.rs::cancel_cancelling_and_finished_jobs_returns_409` | Asserts the whole `detail` |
| `tests/test_api.py::TestCancelJob::test_returns_404_for_unknown_id` | `qjob-daemon/tests/api_jobs.rs::cancel_unknown_id_returns_404` | Asserts the whole `detail` |
| `tests/test_api.py::TestCancelJob::test_returns_403_for_wrong_user` | `qjob-daemon/tests/api_jobs.rs::cancel_of_another_users_job_returns_403` | Asserts the whole `detail` |
| `tests/test_api.py::TestCancelJob::test_root_can_cancel_any_job` | `qjob-daemon/tests/api_jobs.rs::admin_can_cancel_any_job` | The admin is `boss` |
| `tests/test_api.py::TestCancelJob::test_returns_409_for_done_job` | `qjob-daemon/tests/api_jobs.rs::cancel_cancelling_and_finished_jobs_returns_409` | Same test, `done` case |
| `tests/test_api.py::TestCancelJob::test_returns_409_for_already_cancelled` | `qjob-daemon/tests/api_jobs.rs::cancel_cancelling_and_finished_jobs_returns_409` | Same test, `cancelled` case |
| `tests/test_api.py::TestCancelJob::test_persists_cancelled_status` | `qjob-daemon/tests/api_jobs.rs::cancel_queued_job` | Reads the row back |
| `tests/test_api.py::TestGetLog::test_returns_200` | `qjob-daemon/tests/api_jobs.rs::log_without_a_path_says_not_yet_available` |  |
| `tests/test_api.py::TestGetLog::test_not_available_message_when_no_log_path` | `qjob-daemon/tests/api_jobs.rs::log_without_a_path_says_not_yet_available` | Asserts the whole message |
| `tests/test_api.py::TestGetLog::test_returns_log_content` | `qjob-daemon/tests/api_jobs.rs::log_returns_stdout_and_stderr` |  |
| `tests/test_api.py::TestGetLog::test_returns_stderr_content` | `qjob-daemon/tests/api_jobs.rs::log_returns_stdout_and_stderr` |  |
| `tests/test_api.py::TestGetLog::test_invalid_stream_returns_400` | `qjob-daemon/tests/api_jobs.rs::log_invalid_stream_returns_400` | Asserts the whole `detail` |
| `tests/test_api.py::TestGetLog::test_log_response_is_limited_to_tail` | `qjob-daemon/tests/api_jobs.rs::log_is_limited_to_the_tail` | Asserts the exact truncation prefix |
| `tests/test_api.py::TestGetLog::test_invalid_max_bytes_returns_422` | `qjob-daemon/tests/api_jobs.rs::log_out_of_range_max_bytes_returns_422` | Only the status is asserted; Pydantic worded the Python `detail` |
| `tests/test_api.py::TestGetLog::test_response_contains_stream_field` | `qjob-daemon/tests/api_jobs.rs::log_without_a_path_says_not_yet_available` | Asserts `stream` and `job_id` in the same test |
| `tests/test_api.py::TestGetResources::test_returns_200` | `qjob-daemon/tests/api_resources.rs::get_returns_200` |  |
| `tests/test_api.py::TestGetResources::test_response_has_required_fields` | `qjob-daemon/tests/api_resources.rs::response_has_every_field` | Asserts the exact set of fields, including the new ones |
| `tests/test_api.py::TestGetResources::test_used_counts_running_jobs` | `qjob-daemon/tests/api_resources.rs::used_counts_running_jobs` | Python set the stored counter `used_cpus`, which no longer exists; Rust inserts a running job that holds CPUs 0-3 and asserts `used_cpus == 4` derived from it. `usage_is_derived_from_active_jobs` covers the rest of the usage |
| `tests/test_api.py::TestGetResources::test_free_gpu_ids_exclude_running_and_cancelling_jobs` | `qjob-daemon/tests/api_resources.rs::free_gpu_ids_exclude_running_and_cancelling_jobs` |  |
| `tests/test_api.py::TestGetResources::test_free_gpu_ids_without_jobs` | `qjob-daemon/tests/api_resources.rs::free_gpu_ids_without_jobs` |  |
| `tests/test_api.py::TestGetResources::test_free_gpu_ids_are_ascending` | `qjob-daemon/tests/api_resources.rs::free_gpu_ids_are_ascending` | Also asserts `gpu_ids` keeps the administrator's order |
| `tests/test_api.py::TestGetResources::test_free_gpu_ids_ignore_jobs_that_do_not_hold_gpus` | `qjob-daemon/tests/api_resources.rs::free_gpu_ids_ignore_jobs_that_do_not_hold_gpus` |  |
| `tests/test_api.py::TestGetResources::test_no_free_gpu_ids_when_every_gpu_is_held` | `qjob-daemon/tests/api_resources.rs::no_free_gpu_ids_when_every_gpu_is_held` |  |
| `tests/test_api.py::TestGetResources::test_free_gpu_fields_default_when_resource_row_is_missing` | (not ported) | the migration seeds the single `resources` row and nothing deletes it, so the case cannot occur |
| `tests/test_api.py::TestUpdateResources::test_returns_200` | `qjob-daemon/tests/api_resources.rs::put_returns_200` |  |
| `tests/test_api.py::TestUpdateResources::test_non_admin_returns_403` | `qjob-daemon/tests/api_resources.rs::put_by_non_admin_returns_403` | Asserts the whole `detail` and that nothing changed |
| `tests/test_api.py::TestUpdateResources::test_updates_cpus` | `qjob-daemon/tests/api_resources.rs::put_updates_cpus` |  |
| `tests/test_api.py::TestUpdateResources::test_updates_gpus` | `qjob-daemon/tests/api_resources.rs::put_total_gpus_alone_numbers_the_gpus_from_zero` |  |
| `tests/test_api.py::TestUpdateResources::test_updates_gpu_ids` | `qjob-daemon/tests/api_resources.rs::put_updates_gpu_ids` |  |
| `tests/test_api.py::TestUpdateResources::test_put_gpu_ids_reports_free_gpu_ids` | `qjob-daemon/tests/api_resources.rs::put_gpu_ids_reports_free_gpu_ids` |  |
| `tests/test_api.py::TestUpdateResources::test_put_without_gpu_ids_still_reports_free_gpu_fields` | `qjob-daemon/tests/api_resources.rs::put_without_gpu_ids_reports_free_ids_of_stored_configuration` | Also covered by `put_returns_200` and `response_has_every_field`; the free fields are always present |
| `tests/test_api.py::TestUpdateResources::test_put_without_gpu_ids_reports_free_ids_of_stored_configuration` | `qjob-daemon/tests/api_resources.rs::put_without_gpu_ids_reports_free_ids_of_stored_configuration` |  |
| `tests/test_api.py::TestUpdateResources::test_duplicate_gpu_ids_returns_422` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | Asserts the whole `detail`, `gpu_ids` duplicates case |
| `tests/test_api.py::TestUpdateResources::test_updates_mem` | `qjob-daemon/tests/api_resources.rs::put_updates_mem_and_walltime` | Same test also sets `max_walltime_sec` |
| `tests/test_api.py::TestUpdateResources::test_empty_body_returns_422` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | Asserts the whole `detail`, empty body case |
| `tests/test_api.py::TestUpdateResources::test_zero_cpus_returns_422` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | Asserts the whole `detail`, `total_cpus` case |
| `tests/test_api.py::TestUpdateResources::test_negative_gpus_returns_422` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | Only the status is asserted; the extractor words the `detail` of a negative `total_gpus` |
| `tests/test_api.py::TestUpdateResources::test_zero_mem_returns_422` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | Asserts the whole `detail`, `total_mem_mb` case |
| `tests/test_api.py::TestUpdateResources::test_partial_update_preserves_other_fields` | `qjob-daemon/tests/api_resources.rs::put_partial_update_preserves_other_fields` |  |
| `tests/test_api.py::TestUpdateResources::test_crud_rejects_invalid_resource_limits` | `qjob-daemon/tests/api_resources.rs::put_rejects_invalid_bodies_with_422` | The Python test called `crud.set_resources`; Rust has no such layer, so the same limits are checked through `PUT` (`ResourceUpdateRequest::validate`) |
| `tests/test_api.py::TestServiceHttpClient::test_list_jobs_parses_response` | `qjob-client/tests/client.rs::list_parses_the_response` | Canned response instead of a real database |
| `tests/test_api.py::TestServiceHttpClient::test_list_jobs_filters_by_states` | `qjob-client/tests/client.rs::list_query_carries_every_filter_as_the_daemon_parses_it` | The client sends `state`; filtering itself is tested in the daemon |
| `tests/test_api.py::TestServiceHttpClient::test_list_jobs_filters_by_since` | `qjob-client/tests/client.rs::list_query_carries_every_filter_as_the_daemon_parses_it` | The client sends `since` as RFC 3339; filtering itself is tested in the daemon |
| `tests/test_api.py::TestServiceHttpClient::test_list_jobs_sorts_by_priority` | `qjob-client/tests/client.rs::list_query_carries_every_filter_as_the_daemon_parses_it` | The client sends `sort`; ordering itself is tested in the daemon |
| `tests/test_api.py::TestServiceHttpClient::test_get_job_returns_none_for_404` | `qjob-client/tests/client.rs::not_found_is_none` | Also covers `cancel` |
| `tests/test_api.py::TestServiceHttpClient::test_cancel_job_raises_permission_error` | `qjob-client/tests/client.rs::other_error_statuses_of_job_and_cancel_are_errors` | Python raised `PermissionError`; Rust returns `ClientError::Api { status: 403, .. }` |
| `tests/test_api.py::TestServiceHttpClient::test_get_resources_returns_resource_info` | `qjob-client/tests/client.rs::resources_decode_the_fields` | Canned response; the decoded fields are asserted |
| `tests/test_api.py::TestServiceHttpClient::test_get_resources_parses_free_gpu_fields` | `qjob-client/tests/client.rs::resources_parse_the_free_gpu_fields` | Canned response instead of a real database |
| `tests/test_cli_resources.py::TestPrintResources::test_prints_free_gpu_ids_and_gpu_block` | `qjob-cli::table::tests::prints_free_gpu_ids_and_gpu_block` |  |
| `tests/test_cli_resources.py::TestPrintResources::test_free_gpu_lines_follow_the_gpu_ids_line` | `qjob-cli::table::tests::free_gpu_lines_follow_the_gpu_ids_line` |  |
| `tests/test_cli_resources.py::TestPrintResources::test_no_free_gpu_ids_prints_dash_and_zero_block` | `qjob-cli::table::tests::no_free_gpu_ids_prints_dash_and_zero_block` |  |
| `tests/test_cli_resources.py::TestPrintResources::test_omits_free_gpu_lines_when_fields_are_none` | `qjob-cli::table::tests::older_server_payload_prints_the_defaults` | `ResourceResponse` always carries the free-GPU fields, so there is no `None` to omit; absent fields read as empty and 0 and the lines are printed. The test asserts that and the `GPU IDs` line |
| `tests/test_cli_resources.py::TestPrintResources::test_older_server_payload_prints_without_free_gpu_lines` | `qjob-cli::table::tests::older_server_payload_prints_the_defaults` | As above: an older payload prints `Free GPU IDs` as a dash and `GPU block` as 0 instead of leaving the lines out; `Memory(MB)` is asserted |
| `tests/test_cli_resources.py::TestParseResource::test_missing_keys_parse_as_none` | `qjob-cli::table::tests::missing_keys_parse_as_defaults` | Missing keys read as an empty list and 0 (the fields are not `Option`) |
| `tests/test_cli_resources.py::TestParseResource::test_present_keys_are_parsed` | `qjob-cli::table::tests::present_keys_are_parsed` | Parses into `ResourceResponse` |
| `tests/test_cli_resources.py::TestParseResource::test_empty_and_zero_are_not_confused_with_missing` | `qjob-cli::table::tests::empty_and_zero_are_read_as_given` | Empty and 0 are read as given; missing and empty are the same value in Rust |
| `tests/test_dashboard.py::TestElapsed::test_returns_dash_when_start_is_none` | `qjob-cli::dashboard::view::tests::elapsed::returns_dash_when_start_is_none` |  |
| `tests/test_dashboard.py::TestElapsed::test_zero_elapsed` | `qjob-cli::dashboard::view::tests::elapsed::zero_elapsed` |  |
| `tests/test_dashboard.py::TestElapsed::test_one_hour` | `qjob-cli::dashboard::view::tests::elapsed::one_hour` |  |
| `tests/test_dashboard.py::TestElapsed::test_mixed_hms` | `qjob-cli::dashboard::view::tests::elapsed::mixed_hms` |  |
| `tests/test_dashboard.py::TestElapsed::test_naive_start_treated_as_utc` | `qjob-cli::dashboard::view::tests::elapsed::naive_start_treated_as_utc` | The API type reads an offset-less value as UTC; the test goes through JSON |
| `tests/test_dashboard.py::TestElapsed::test_never_returns_negative` | `qjob-cli::dashboard::view::tests::elapsed::never_returns_negative` |  |
| `tests/test_dashboard.py::TestRenderHeader::test_no_error_contains_qjob` | `qjob-cli::dashboard::view::tests::header::no_error_contains_qjob` | Drawn through `draw` at 120x40 with a snapshot; the time is `DashData::now`, in UTC |
| `tests/test_dashboard.py::TestRenderHeader::test_error_message_is_displayed` | `qjob-cli::dashboard::view::tests::header::error_message_is_displayed` | Drawn through `draw` at 120x40 with a snapshot |
| `tests/test_dashboard.py::TestRenderHeader::test_no_error_contains_timestamp_digits` | `qjob-cli::dashboard::view::tests::header::no_error_contains_timestamp_digits` | Asserts the exact UTC time instead of any digit |
| `tests/test_dashboard.py::TestRenderResources::test_unavailable_when_none` | `qjob-cli::dashboard::view::tests::resources::unavailable_when_none` | Drawn through `draw` at 120x40 with a snapshot |
| `tests/test_dashboard.py::TestRenderResources::test_cpu_usage_displayed` | `qjob-cli::dashboard::view::tests::resources::cpu_usage_displayed` | Asserts the whole `8/32  (24 free)` text |
| `tests/test_dashboard.py::TestRenderResources::test_gpu_usage_displayed` | `qjob-cli::dashboard::view::tests::resources::gpu_usage_displayed` | Asserts the whole `2/4  (2 free)` text |
| `tests/test_dashboard.py::TestRenderResources::test_memory_in_gigabytes` | `qjob-cli::dashboard::view::tests::resources::memory_in_gigabytes` | Asserts the whole `64G/128G  (64.0G free)` text |
| `tests/test_dashboard.py::TestRenderResources::test_zero_total_gpu_shows_na` | `qjob-cli::dashboard::view::tests::resources::zero_total_gpu_shows_na` |  |
| `tests/test_dashboard.py::TestRenderResources::test_free_gpu_ids_and_largest_block_displayed` | `qjob-cli::dashboard::view::tests::resources::free_gpu_ids_and_largest_block_displayed` |  |
| `tests/test_dashboard.py::TestRenderResources::test_free_gpu_row_omitted_when_server_did_not_report_it` | `qjob-cli::dashboard::view::tests::resources::free_gpu_row_omitted_when_server_did_not_report_it` | Missing fields arrive as empty and 0; the row is left out when GPUs are free but no IDs are listed |
| `tests/test_dashboard.py::TestRenderResources::test_free_gpu_row_omitted_without_gpus` | `qjob-cli::dashboard::view::tests::resources::free_gpu_row_omitted_without_gpus` |  |
| `tests/test_dashboard.py::TestRenderResources::test_no_free_gpu_ids_shows_dash_and_zero_block` | `qjob-cli::dashboard::view::tests::resources::no_free_gpu_ids_shows_dash_and_zero_block` |  |
| `tests/test_dashboard.py::TestRenderResources::test_free_gpu_ids_without_largest_block` | `qjob-cli::dashboard::view::tests::resources::free_gpu_ids_without_largest_block` | A block length of 0 next to listed IDs counts as not reported |
| `tests/test_dashboard.py::TestRenderStats::test_all_counts_present` | `qjob-cli::dashboard::view::tests::stats::all_counts_present` | Counts come from `DashData::counts`, not from the listed jobs |
| `tests/test_dashboard.py::TestRenderStats::test_labels_present` | `qjob-cli::dashboard::view::tests::stats::labels_present` |  |
| `tests/test_dashboard.py::TestRenderRunningJobs::test_empty_shows_placeholder` | `qjob-cli::dashboard::view::tests::running::empty_shows_placeholder` |  |
| `tests/test_dashboard.py::TestRenderRunningJobs::test_job_id_displayed` | `qjob-cli::dashboard::view::tests::running::job_id_displayed` | Also asserts the column names and the elapsed time |
| `tests/test_dashboard.py::TestRenderRunningJobs::test_job_user_displayed` | `qjob-cli::dashboard::view::tests::running::job_user_displayed` |  |
| `tests/test_dashboard.py::TestRenderRunningJobs::test_count_in_title` | `qjob-cli::dashboard::view::tests::running::count_in_title` | Asserts the whole title `Running  (3)` |
| `tests/test_dashboard.py::TestRenderQueuedJobs::test_empty_shows_placeholder` | `qjob-cli::dashboard::view::tests::queued::empty_shows_placeholder` |  |
| `tests/test_dashboard.py::TestRenderQueuedJobs::test_priority_displayed` | `qjob-cli::dashboard::view::tests::queued::priority_displayed` |  |
| `tests/test_dashboard.py::TestRenderQueuedJobs::test_overflow_shows_more_suffix` | `qjob-cli::dashboard::view::tests::queued::overflow_shows_more_suffix` | The count in the title comes from `DashData::counts` |
| `tests/test_dashboard.py::TestRenderQueuedJobs::test_no_overflow_within_limit` | `qjob-cli::dashboard::view::tests::queued::no_overflow_within_limit` |  |
| `tests/test_dashboard.py::TestRenderRecentJobs::test_empty_shows_placeholder` | `qjob-cli::dashboard::view::tests::recent::empty_shows_placeholder` |  |
| `tests/test_dashboard.py::TestRenderRecentJobs::test_done_job_displayed` | `qjob-cli::dashboard::view::tests::recent::done_job_displayed` |  |
| `tests/test_dashboard.py::TestRenderRecentJobs::test_failed_job_and_exit_code_displayed` | `qjob-cli::dashboard::view::tests::recent::failed_job_and_exit_code_displayed` |  |
| `tests/test_dashboard.py::TestRenderRecentJobs::test_exit_code_dash_when_none` | `qjob-cli::dashboard::view::tests::recent::exit_code_dash_when_none` |  |
| `tests/test_dashboard.py::TestBuildLayout::test_renders_without_error` | `qjob-cli::dashboard::view::tests::layout::renders_without_error` | `draw` replaces `_build_layout`; the fetch is a separate function that is not unit tested |
| `tests/test_dashboard.py::TestBuildLayout::test_connection_error_shows_error_in_header` | `qjob-cli::dashboard::view::tests::layout::connection_error_shows_error_in_header` | The error is data (`DashData::error`), not an exception |
| `tests/test_dashboard.py::TestBuildLayout::test_memory_row_stays_visible_next_to_the_free_ids_row` | `qjob-cli::dashboard::view::tests::layout::memory_row_stays_visible_next_to_the_free_ids_row` | Drawn at 100x40; wrapped details go on their own line |

## Python test counts

| File | Tests |
| --- | --- |
| test_api | 89 |
| test_parser | 53 |
| test_scheduling | 52 |
| test_runner | 42 |
| test_scheduler | 38 |
| test_models_database | 37 |
| test_dashboard | 36 |
| test_gpu_blocks | 22 |
| test_cli_resources | 8 |
| Total | 377 |
