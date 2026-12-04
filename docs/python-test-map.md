# Python test map

Maps each Python test to its Rust counterpart, or records why it was not ported.

| Python のテスト | Rust のテスト | 備考 |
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
| `tests/test_gpu_blocks.py::TestFindContiguousBlock::test_negative_count_returns_empty_list` | `qjob-core::—` | Not ported: count is usize, so a negative count cannot be expressed |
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
| `tests/test_models_database.py::TestJobId::test_id_is_assigned` | `qjob-core::job::tests::job_id::is_twelve_hex_digits` | Tests JobId::generate; Job::from_directives comes with the DB types |
| `tests/test_models_database.py::TestJobId::test_ids_are_unique` | `qjob-core::job::tests::job_id::ids_are_unique` |  |
| `tests/test_models_database.py::TestJobStatus::test_queued_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_running_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_done_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_failed_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |
| `tests/test_models_database.py::TestJobStatus::test_cancelled_value` | `qjob-core::job::tests::job_status::literal_values` | One test covers the literals |

## Python test counts

| ファイル | 件数 |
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
| 計 | 377 |
