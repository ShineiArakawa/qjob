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
