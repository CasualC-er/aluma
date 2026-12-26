# Conformance matrix

Every numbered rule of `documentation/language_reference.md` and the test or tests that
pin it. The plan makes this a Phase 0 deliverable and a Phase 8 CI gate (ADR-013.4),
for one reason: with no interpreter, a codegen or semantic bug surfaces only as a wrong
answer, so coverage *is* the safety net. A rule with no test is not implemented, however
much code appears to implement it.

**How to use it.** Implementing a rule means adding its row here with the test that
pins it. A row with no test is a rule the compiler may get wrong silently. The matrix
is checked in CI from Phase 8; until then it is checked by hand at the end of each
phase.

Status values: `tested` (a test pins it), `partial` (some cases pinned), `todo`.

A row naming a directory under `tests/conformance/` is a test the compiler binary is
actually run against, end to end, by `src/almc0/tests/conformance.rs`. A row naming a
Rust test is a unit test of a component. Both count, but only the first kind proves the
diagnostic a user sees.

Where a test lives:

| Place | Holds |
|---|---|
| `tests/docs/` | extracted from the documents; see `INVENTORY.md` |
| `tests/conformance/` | hand-written, one per rule the documents do not reach |
| `src/*/src/**.rs` `#[cfg(test)]` | unit tests of a component against the spec text |
| `src/almc0/tests/` | whole-corpus integration tests |

---

## The errors the specification names explicitly

These are the sentences in the reference that say "is a compile error" or "is an error".
They are the floor, not the whole list: most rules are stated as "must", "cannot" or
"only", and each of those is an error too. The Phase 2 and Phase 8 sections of `TODO.md`
enumerate those, and rows are added here as each is implemented.

| § | Rule | Test | Status |
|---|---|---|---|
| [2] | a literal larger than the largest `int`, except `9223372036854775808` / `0x8000000000000000` under `_` | `lex.rs::the_over_max_rule_and_its_two_spellings`, `parse.rs::the_over_max_literal_is_legal_only_under_underscore`, `tests/conformance/lex-over-max-literal` | tested |
| [2] | any escape outside `\n \t \r \0 \\ \' \" \u{h}` | `lex.rs::the_escape_set_is_exactly_the_one_in_the_spec`, `tests/conformance/lex-escape-set` | tested |
| [2] | a literal cannot contain a raw line break | `lex.rs::a_literal_cannot_hold_a_raw_line_break` | tested |
| [2] | a char literal denotes exactly one code point | `lex.rs::a_char_literal_is_exactly_one_code_point` | tested |
| [2] | a `fixed` literal is decimal (amendment A-001) | `lex.rs::a_fixed_literal_is_decimal_only` | tested |
| [4.1] | `import` lines come before the other declarations | `parse.rs::generic_lines_come_first_and_imports_next` | partial |
| [4.1] | using a library name before the declaration that hides it | — | todo |
| [4.1] | `private` on anything other than the declarations it may prefix | — | todo |
| [4.3] | a type group cannot contain a cycle of containment by value; an alias loop | — | todo |
| [4.4] | instantiations nest at most 32 deep | — | todo |
| [5] | calling a function as a plain statement; `void` on a procedure with no result | — | todo |
| [7.4] | `/` with two `int` operands | `check.rs::slash_on_two_ints_is_rejected_in_an_expression`, `tests/conformance/check-number-rules` | tested |
| [7.4] | two different tags in `+`, `-` or a comparison | `check.rs::two_different_tags_do_not_mix_under_plus_or_minus`, `check.rs::the_comparisons_take_the_tag_rule_too`, `tests/conformance/check-assignment-and-tags` | tested |
| [10] | relations do not chain | `parse.rs::relations_do_not_chain`, `tests/conformance/parse-relations-do-not-chain` | tested |
| [10] | every other shape of syntax error | `parse.rs::a_negative_test_for_each_shape_of_syntax_error` | partial |

## Lexical structure [2]

| Rule | Test | Status |
|---|---|---|
| identifiers are ASCII, case-sensitive, no underscores | `lex.rs::identifiers_are_ascii_and_hold_no_underscore` | tested |
| the 52 reserved words | `token.rs::the_keyword_table_is_the_one_in_the_specification` | tested |
| `#` to end of line, not inside a literal | `lex.rs::comments_run_to_the_end_of_the_line` | tested |
| integer literals, decimal and `0x` | `lex.rs::integer_literals_decimal_and_hex` | tested |
| `fixed` literal scale is the digits after `v` | `lex.rs::fixed_literals_keep_their_digits_and_scale` | tested |
| `\u{h}`: one to six digits, a valid code point | `lex.rs::unicode_escapes` | tested |
| the glyph table, and the absence of a not-equal glyph | `token.rs::the_glyph_table_holds_what_the_specification_lists`, `lex.rs::there_is_no_not_equal_glyph` | tested |
| char literals: the rules have no cover in the extracted corpus | `lex.rs` unit tests only — see README | partial |

## Grammar [10]

| Rule | Test | Status |
|---|---|---|
| every declaration form | `parse.rs::the_declaration_forms_of_section_four` | tested |
| `also` and `private` prefixes | `parse.rs::also_and_private_prefix_a_declaration` | tested |
| every type form | `parse.rs::every_type_of_section_three` | tested |
| every statement form | `parse.rs::every_statement_of_section_five` | tested |
| precedence levels 1–8 | `parse.rs::precedence_follows_the_levels_of_section_six` | tested |
| `not` binds looser than the comparisons | `parse.rs::not_binds_looser_than_a_comparison` | tested |
| selectors on a call result | `parse.rs::selectors_are_allowed_on_a_call_result` | tested |
| `garg` is a type or an expression | `parse.rs::a_generic_argument_may_be_a_type_or_an_expression` | tested |
| the whole grammar, over the documents' examples | `src/almc0/tests/parse_corpus.rs` | tested |

## Modules and visibility [4.1] — Phase 2

| Rule | Test | Status |
|---|---|---|
| a module is its file name without the extension, an identifier that is not a keyword | `load.rs::what_may_be_a_module_name` | tested |
| `A` is `A.alm`, searched on `--path`, first match wins | `load.rs::the_first_directory_on_the_path_wins` | tested |
| `--path` defaults to the main module's directory [8.9] | `load.rs::the_path_defaults_to_the_main_modules_directory` | tested |
| the implementation's modules are searched after the path | `load.rs::an_implementation_module_needs_no_file` | tested |
| a program's own `Net.alm` takes the implementation's place | `load.rs::a_programs_own_net_takes_the_implementations_place` | tested |
| the program is the main module and everything it imports, transitively | `load.rs::a_module_imports_come_before_it`, `load.rs::a_diamond_loads_the_shared_module_once` | tested |
| an instance import loads the generic module [4.4] | `load.rs::an_instance_import_loads_the_generic_module` | tested |
| a module cannot import itself | `load.rs::a_module_cannot_import_itself`, `tests/conformance/load-self-import` | tested |
| the imports must not form a cycle, and the error names the cycle | `load.rs::a_cycle_is_reported_naming_the_cycle`, `tests/conformance/load-import-cycle` | tested |
| a module that is not on the path | `load.rs::a_missing_module_names_no_directory`, `tests/conformance/load-missing-module` | tested |
| only the main module may declare `start` | `load.rs::only_the_main_module_may_declare_start`, `tests/conformance/load-start-outside-main` | tested |
| the main module must declare `start`, in one of the four forms [9.1] | — | todo |
| imports are not transitive | `resolve.rs::imports_are_not_transitive`, `tests/conformance/resolve-imports-not-transitive` | tested |
| one flat namespace per module | `resolve.rs::a_module_has_one_namespace` | tested |
| an imported module's name occupies the namespace | `resolve.rs::an_imported_module_name_occupies_the_namespace` | tested |
| two modules may declare the same name | `resolve.rs::two_modules_may_declare_the_same_name` | tested |
| `std` is imported automatically, unqualified or qualified | `resolve.rs::the_library_is_in_scope_unqualified_and_qualified` | tested |
| a top-level declaration hides a library name; `std::name` still reaches it | `resolve.rs::a_declaration_hides_a_library_name_but_std_still_reaches_it` | tested |
| a use before the hiding declaration is an error, not the library name | `resolve.rs::using_a_hidden_library_name_before_its_declaration_is_an_error`, `tests/conformance/resolve-use-before-declaration` | tested |
| the unhidable names, for declarations, parameters and locals | `resolve.rs::an_unhidable_library_name_cannot_be_declared_or_shadowed`, `library.rs::the_unhidable_list_is_the_one_in_the_spec`, `tests/conformance/resolve-unhidable-library-name` | tested |
| `std` cannot be declared [2] | `resolve.rs::std_cannot_be_declared` | tested |
| `private` on a declaration, across modules | `resolve.rs::a_private_name_cannot_be_used_from_another_module`, `tests/conformance/resolve-private-across-modules` | tested |
| `private` record fields, and private types in visible signatures | — | todo (needs the type graph) |
| qualification has one level only: no `A::B::c` | the grammar admits only one level; `parse.rs` | tested |
| declaration before use, and `also` groups [4.3] | `resolve.rs::a_group_lets_its_members_name_each_other`, `resolve.rs::without_also_a_forward_reference_is_an_error`, `resolve.rs::also_cannot_come_first_or_follow_the_wrong_kind`, `tests/conformance/resolve-also-group-rules` | tested |
| a name must denote the right kind of thing | `resolve.rs::a_name_must_denote_the_right_kind_of_thing` | tested |
| the library's names and kinds [9] | `library.rs` tests | tested |

## Constants and arithmetic [4], [7.3], [7.4] — Phase 2

| Rule | Test | Status |
|---|---|---|
| `fixed` is exact, unbounded in intermediates | `decimal.rs::precision_is_unbounded` | tested |
| add and subtract take the larger scale; multiply adds them | `decimal.rs::addition_and_subtraction_take_the_larger_scale`, `decimal.rs::multiplication_adds_the_scales`, `consts.rs::fixed_arithmetic_follows_the_scale_rules` | tested |
| comparison is by value, so `1v5 = 1v50` | `decimal.rs::comparison_is_by_value_not_by_scale` | tested |
| division gives the sum of the scales | `decimal.rs::the_worked_examples_of_section_seven_four` | tested |
| the six rounding modes | `decimal.rs::every_rounding_mode_of_section_seven_four` | tested |
| `rescale` fills zeros when `k` is larger | `decimal.rs::rescaling_upward_fills_in_zeros_and_loses_nothing` | tested |
| the number text rules of [9.2] | `decimal.rs::the_number_text_rules_of_nine_two` | tested |
| `int` arithmetic is checked; overflow is an error | `consts.rs::integer_arithmetic_is_checked` | tested |
| `div` and `mod` are Euclidean | `consts.rs::div_and_mod_are_euclidean`, `consts.rs::euclidean_handles_the_min_int_case`, `tests/conformance/run-int-arithmetic` | tested |
| `/` with two `int` operands is a compile error | `consts.rs::slash_on_two_ints_is_a_compile_error` | tested |
| a zero divisor | `consts.rs::div_and_mod_are_euclidean`, `decimal.rs::a_zero_divisor_is_reported_rather_than_panicking` | tested |
| `enum A, B, C` declares the ints 0, 1, 2 | `consts.rs::a_constant_may_name_an_earlier_constant_or_an_enum_name` | tested |
| a constant may name an earlier constant, including another module's | `consts.rs::a_constant_of_another_module` | tested |
| a constant expression contains no calls (amendment A-004) | `consts.rs::what_is_not_a_constant`, `tests/conformance/consts-no-calls` | tested |
| the `rounded` assignment rules, and single rounding | — | todo |
| a value fits a `fixed(p, s)`'s integer part | `decimal.rs::digit_counts_are_what_an_assignment_checks` | tested |
| "a `fixed` is assigned to an `int` under the assignment rule": `LostPrecision` for a fractional digit, `rounded` to round it away, `Overflow` past a 64-bit `int` [7.4] | `tests/conformance/run-fixed-to-int`, `tests/conformance/lower-rounding` | tested |
| "There are no conversion procedures": an `int` argument to a `fixed` parameter and a `fixed` argument to an `int` one convert at the call, and the temporary [7.2] aliases has the parameter's own scale | `tests/conformance/run-fixed-to-int` | tested |

## Types [3.3], [3.5], [4.3], [7.1], [7.4] — Phase 2

| Rule | Test | Status |
|---|---|---|
| type identity is by name; every `record` is its own type | `types.rs::type_identity_is_by_name` | tested |
| two spellings of a predefined or constructed type are one type | `types.rs::a_constructed_type_is_interned_so_two_spellings_are_one_type` | tested |
| a named number type carries its name as a tag | `types.rs::a_named_number_type_carries_a_tag` | tested |
| zero values [3.3] | `types.rs::zero_values_follow_section_three_three` | tested |
| `=` only on reference-free values [7.1] | `types.rs::equality_is_defined_only_on_reference_free_values` | tested |
| `~` only on references, mailboxes and views [7.1] | `types.rs::identity_is_defined_only_on_references_mailboxes_and_views` | tested |
| `fixed(p, s)`: p >= 1 and 0 <= s <= p | `types.rs::the_fixed_precision_and_scale_rules`, `tests/conformance/types-fixed-scale-bounds` | tested |
| `tap R` and `tap array of T` exist and are distinct from `ref` [3.2, 7.6] | `parse.rs::every_type_of_section_three`, `tests/conformance/check-ownership-and-taps` | tested |
| taking a tap: `ref R` to `tap R` is accepted [7.6] | `check.rs::a_tap_is_taken_by_assigning_an_owning_reference_to_it`, `tests/conformance/check-ownership-and-taps` | tested |
| a tap cannot become an owner [7.6] | `check.rs::a_tap_cannot_become_an_owner`, `tests/conformance/check-ownership-and-taps` | tested |
| a tap reaches fields, elements and `~` as a borrow does [7.1, 7.6] | `check.rs::a_tap_reaches_fields_elements_and_identity`, `tests/conformance/check-ownership-and-taps` | tested |
| `byte` is 0 to 255 and mixes with `int` [7.3] | `check.rs::a_byte_is_a_number_that_mixes_with_int`, `tests/conformance/check-ownership-and-taps` | tested |
| a move empties its source; overwriting an owner releases first [7.6] | `check.rs::a_local_ref_may_still_be_moved_and_a_tap_may_be_stored`, `tests/lowering.rs` (the `release` then `move` of `store`) | tested |
| the two borrow clauses: no storing a `ref` parameter, no returning it [7.2, 7.6] | see "a borrow may not reach an owning place" under Ownership (A-009) | tested |
| a `byte` out of range on assignment raises `Overflow` [7.3] | — | todo (`almbe`) |
| an array of `n` bytes is ⌈n / 8⌉ units, on its own and as a field; a `byte` alone is 1 [8.4, 7.3] | `ir::tests::the_sizes_of_section_eight_four` | tested |
| a `tap` is rejected in a message, published or shared type [8.2, 8.12, 4.2] | `check.rs::a_tap_cannot_be_sent_received_published_or_shared` | tested |
| `--tasks` and `--total-memory` are checked at the numbering boundary [8.1, 8.9] | — | todo |
| an array length is a constant | `types.rs::an_array_length_comes_from_a_constant` | tested |
| a record cannot declare one field twice | `types.rs::a_record_cannot_declare_one_field_twice` | tested |
| no by-value containment cycle; the error names the cycle [4.3] | `types.rs::a_containment_cycle_by_value_is_an_error_naming_the_cycle`, `types.rs::a_type_that_holds_itself_by_value_is_an_error`, `tests/conformance/types-containment-cycle` | tested |
| no alias loop [4.3] | `types.rs::an_alias_loop_is_an_error`, `tests/conformance/types-alias-loop` | tested |
| a cycle through `ref` is allowed | `types.rs::a_cycle_through_ref_is_allowed` | tested |
| the library's types [9] | `types.rs::the_library_types_resolve` | tested |
| a generic type parameter is opaque [4.4] | `types.rs::a_generic_type_parameter_is_opaque` | tested |
| the predefined exceptions are in scope everywhere [7.5] | `library.rs::the_predefined_exceptions_are_in_scope`, `resolve.rs::an_exception_is_not_a_value_and_a_value_is_not_an_exception` | tested |
| named number types' tag rules in expressions | `check.rs::two_different_tags_do_not_mix_under_plus_or_minus`, `check.rs::the_comparisons_take_the_tag_rule_too`, `check.rs::a_tagged_value_does_not_go_into_a_differently_tagged_variable` | tested |

## Expressions [6], [7.1], [10] — Phase 2

| Rule | Test | Status |
|---|---|---|
| a field must exist on the record, and a `ref` is followed | `check.rs::a_field_must_exist_on_the_record`, `check.rs::a_ref_is_followed_to_select_a_field` | tested |
| only a record has fields; only an array is indexed | `check.rs::only_a_record_has_fields_and_only_an_array_is_indexed`, `check.rs::indexing_gives_the_element_type` | tested |
| a private field is reachable only in its declaring module [4.1] | `check.rs::a_private_field_is_reachable_only_in_its_own_module`, `check.rs::a_visible_field_of_another_modules_record_is_fine`, `tests/conformance/check-private-field` | tested |
| `=` only where [7.1] defines it, and on one type [3.5] | `check.rs::equality_is_rejected_where_the_spec_forbids_it`, `check.rs::equality_is_allowed_on_reference_free_values`, `check.rs::equality_needs_two_values_of_one_type`, `tests/conformance/check-equality-and-identity` | tested |
| `~` only on references, mailboxes and views [7.1] | `check.rs::identity_is_rejected_where_the_spec_forbids_it`, `check.rs::identity_is_allowed_on_references_mailboxes_and_views`, `tests/conformance/check-equality-and-identity` | tested |
| `and`, `or`, `not` and the conditions of `if` and `while` are `bool` | `check.rs::a_condition_must_be_a_bool`, `check.rs::a_bool_condition_is_accepted_in_every_form` | tested |
| a private type may appear in a visible signature [4.1] | `check.rs::a_private_type_may_appear_in_a_visible_signature`, `tests/conformance/check-private-type-in-signature` | tested |
| the scale rules of `+ - * /` and `int` as scale 0 [7.4] | `check.rs::the_scale_rules_of_section_seven_four`, `tests/conformance/check-number-rules` | tested |
| `/` on two `int`s is an error, in an expression as well as a constant [7.4] | `check.rs::slash_on_two_ints_is_rejected_in_an_expression`, `consts.rs::slash_on_two_ints_is_a_compile_error` | tested |
| `div` and `mod` take two `int` values [7.3] | `check.rs::div_and_mod_take_two_ints` | tested |
| arithmetic, `_` and ordering need numbers | `check.rs::arithmetic_needs_numbers`, `check.rs::ordering_compares_numbers_or_two_chars` | tested |
| two numbers compare with `=` whatever their scales [7.4] | `check.rs::two_numbers_compare_with_equals_whatever_their_scales` | tested |
| calls: argument count, types, and the exact match of a procedure parameter [7.2] | `check.rs::a_call_matches_the_signature_in_count_and_in_type`, `check.rs::a_procedure_parameter_takes_a_procedure_name_that_matches_exactly`, `tests/conformance/check-calls-and-statements` | tested |
| `void` required and forbidden [5] | `check.rs::a_result_is_never_discarded_by_accident`, `tests/conformance/check-calls-and-statements` | tested |
| what may be assigned to what: underlying type and declared name (amendment A-005) | `check.rs::two_declared_types_with_one_underlying_type_do_not_mix`, `check.rs::an_unnamed_value_goes_into_a_variable_of_a_named_type`, `check.rs::an_unrelated_type_is_not_assignable`, `check.rs::a_record_variable_does_not_take_a_number`, `tests/conformance/check-assignment-and-tags` | tested |
| a tagged value does not go into a differently tagged variable; an untagged one goes either way [7.4] | `check.rs::a_tagged_value_does_not_go_into_a_differently_tagged_variable`, `check.rs::an_untagged_value_goes_either_way`, `tests/conformance/check-assignment-and-tags` | tested |
| `+` and `-` keep a tag; every other operation gives an untagged result; `_` keeps it (amendment A-006) [7.4] | `check.rs::a_tag_mixes_with_an_untagged_value_and_keeps_the_tag`, `check.rs::every_other_operation_gives_an_untagged_result`, `check.rs::negation_keeps_the_tag`, `tests/conformance/check-assignment-and-tags` | tested |
| `nil` goes only where `nil` is the zero value [3.3]; `=` is not defined on it [7.1] | `check.rs::nil_goes_only_where_nil_is_the_zero_value`, `check.rs::equality_is_not_defined_on_nil`, `tests/conformance/check-assignment-and-tags` | tested |
| only a variable is assigned to: not a constant, enumeration name, procedure or shared value [4], [4.1], [4.2] | `check.rs::a_constant_an_enumeration_name_and_a_procedure_are_not_variables`, `check.rs::a_shared_value_is_not_a_variable`, `tests/conformance/check-assignment-and-tags` | tested |
| `rounded` is written on an assignment of a number [7.4] | `check.rs::rounded_rounds_a_number`, `tests/conformance/check-assignment-and-tags` | tested |
| a constant and an enumeration name are numbers in an expression [4], [4.1] | `check.rs::a_constant_and_an_enumeration_name_are_numbers` | tested |
| the rounding-step set, and single rounding [7.4] | `rounding.rs` (six tests), `check.rs::a_rounded_assignment_that_rounds_once_says_nothing`, `check.rs::a_rounded_assignment_that_rounds_twice_says_so`, `tests/conformance/check-double-rounding` | tested |
| a multi-step `rounded` assignment warns and still compiles (QUESTIONS §7) | `tests/conformance/check-double-rounding` | tested |
| `scaleOf(x)` folds to a constant `int`, for a variable as well as a constant (A-004) [9.5] | `consts.rs::scale_of_is_the_one_call_that_folds`, `check.rs::scale_of_supplies_a_scale`, `types.rs::the_scale_of_a_number_type` | tested |
| no other call folds in a constant expression (A-004) [4] | `consts.rs::scale_of_is_the_one_call_that_folds`, `tests/conformance/consts-no-calls` | tested |
| a `share` read has its declared type [4.2] | `check.rs::scale_of_supplies_a_scale` | tested |
| `divide` and `rescale`, with and without a mode; the six modes [7.4], [9.5] | `check.rs::divide_and_rescale_give_the_scale_they_are_asked_for`, `check.rs::a_rounding_mode_is_one_of_the_six`, `tests/conformance/check-rounding-steps` | tested |
| a scale argument is a constant `int` of 0 or more [7.4] | `check.rs::a_scale_argument_is_a_constant_expression`, `tests/conformance/check-rounding-steps` | tested |
| the whole-part, unit and `power` built-ins and their result scales [9.5] | `check.rs::the_whole_part_and_unit_built_ins_give_an_int`, `check.rs::power_of_a_fixed_base_multiplies_the_scale`, `tests/conformance/check-rounding-steps` | tested |
| a built-in reports its argument count, and a module may hide one [4.1], [9] | `check.rs::a_built_in_reports_its_argument_count_and_its_operands`, `check.rs::a_module_may_hide_a_built_in` | tested |
| selectors on a call result [6] | `check.rs::a_call_matches_the_signature_in_count_and_in_type` (a field of a `ref` result) | tested |

## Other semantics [4.2]–[4.4], [7] — Phase 2

| Rule | Test | Status |
|---|---|---|
| `return` matches the declared result, and a procedure without one may not return a value [5.1] | `check.rs::return_matches_the_declared_result`, `tests/conformance/check-calls-and-statements` | tested |
| `exit` and `next` only inside `while`; `defer` not inside `while` [5.1] | `check.rs::exit_and_next_need_a_loop_and_defer_may_not_be_in_one`, `tests/conformance/check-calls-and-statements` | tested |
| a nameless handler is the last one [5.2] | `check.rs::a_nameless_handler_must_be_last` | tested |
| a message, a published value and a shared value refuse what cannot travel [4.2], [8.2], [8.12] | `check.rs::a_message_a_published_value_and_a_shared_value_refuse_what_cannot_travel`, `tests/conformance/check-ownership-and-taps` | tested |
| `spawn`: the movable arguments are variables of the exact type, no `inbox` or `task`, plain data is a message type [8.1] | `check.rs::spawn_checks_its_body_and_its_arguments`, `tests/conformance/check-calls-and-statements` | tested |
| `start` has one of the four forms [9.1] | `check.rs::start_has_one_of_four_forms` | tested |
| `len` takes an array and gives an `int`; `fixedStr` parses a string [9] | `check.rs::len_takes_an_array_and_gives_an_int` | tested |
| a generic module is not the main module and declares no `start` [4.4] | `tests/conformance/check-generic-instances` | tested |
| an instance gives one argument per `generic` line, of the kind that line asks for [4.4] | `resolve.rs::an_instance_gives_one_argument_per_generic_line`, `resolve.rs::the_three_instance_holes_of_review_pass_five` | tested |
| a constant argument fits its declared type; a procedure argument matches the declared signature with the type parameters replaced [4.4] | `tests/conformance/check-generic-instances` | tested |
| an opaque `T` refuses `=`, ordering, arithmetic, `nil`, indexing and field selection, transitively [4.4] | `check.rs::an_opaque_type_parameter_refuses_every_operation_four_four_names` | tested |
| instantiations nest at most 32 deep, and the error names the chain [4.4] | `check.rs::instantiations_nest_at_most_thirty_two_deep` | tested |
| one instance per (generic module, arguments), wherever imported [4.4] | `tests/conformance/run-generic-instances`, `types.rs::two_names_for_the_same_arguments_are_one_instance` | tested |
| different arguments give different instances, with different types and exceptions [4.4] | `tests/conformance/run-generic-instances`, `types.rs::different_arguments_are_different_instances_with_different_types` | tested |
| the types, exceptions, shared values and procedures of an instance exist once per instance [4.4] | `tests/conformance/run-generic-instances` (two `Box$n` modules, each with its own `Empty`), `tests/golden/conformance__run-generic-instances.ir` | tested |
| a type parameter reaching a procedure's parameters and result is substituted per instance [4.4] | `types.rs::a_procedures_parameter_type_is_substituted_too`, `tests/golden/conformance__run-generic-instances.ir`, where the two instances' pop procedures give `int` and `bool` | tested |
| a `generic proc` parameter is called like any procedure, and the call reaches the given one [4.4] | `tests/docs/language_reference/019-a-generic-module`, where the module's `equal` reaches the library procedure the import gave it, `tests/conformance/check-generic-instances` | tested |
| a generic module's statements are charged once per instance [4.4, 8.4] | `charges.rs::the_statement_condition_and_entry_charges_match_the_source` | tested |
| a `generic const` in a *type* position (`array [N] of T`) | — | todo — it needs a structural type that carries a parameter; a value position works |
| the message and share checks applied to an instantiated type, reported at the import [4.4] | — | todo |

Further rows are added as each remaining rule is implemented, with its negative test. The
enumeration to work through is the Phase 2 checklist in `TODO.md`, which was derived from
these sections; nothing there may be ticked without a row here.

## Ownership [7.2], [7.6], [8.2], [8.12], [4.2] — Phase 3

| Rule | Test | Status |
|---|---|---|
| taking a tap: `ref R` to `tap R` is accepted, the reverse refused [7.6] | `check.rs::a_local_ref_may_still_be_moved_and_a_tap_may_be_stored`, `tests/conformance/check-ownership-and-taps` | tested |
| a borrow may not reach an owning place — field, element, local or the caller's result (A-009) | `check.rs::a_borrow_cannot_be_stored_in_a_field_or_an_element`, `::a_borrow_cannot_be_returned`, `::a_borrow_cannot_be_the_source_of_a_move`, `tests/conformance/check-borrow-clauses` | tested |
| a borrow may become a `tap`, and that `tap` may be stored or returned [7.2] | `check.rs::a_borrow_may_become_a_tap_and_the_tap_may_escape` | tested |
| a borrow may be passed on, and what it reaches may be moved [7.2] | `check.rs::a_borrow_may_be_passed_on_and_what_it_reaches_may_be_moved` | tested |
| a `tap` is refused in a message type [8.2] | `check.rs::a_tap_cannot_be_sent_received_published_or_shared` | tested |
| a `tap` is refused in a published type [8.12] and in a shared value [4.2] | `check.rs::a_tap_cannot_be_sent_received_published_or_shared` | tested |
| a move empties the source, and overwriting a non-`nil` owner releases first [7.6] | `tests/lowering.rs`, `tests/conformance/lower-byte-and-selectors` (`release` then `move` at every owning write) | tested |
| the source of a move is emptied **before** the target is released, where the source can lie inside it (A-013) | `tests/conformance/run-generic-instances`, `tests/docs/language_reference/010-modules` (`l.head := l.head.link`), `tests/golden/docs__language_reference__010-modules.ir` | tested |
| `byte` range-checked on assignment, with no wrapping [7.3] | `ir::verify::tests::narrowing_into_a_byte_place_needs_its_check`, `tests/lowering.rs::byte_narrowing_is_checked_and_a_call_result_takes_selectors` | tested |

## The IR and its artifact (`documentation/ir.md`) — Phase 3

Not rules of the language: rules of the form the two compilers must agree on, byte for
byte, for the fixpoint test and the `almc0`-vs-`almc` differential to mean anything.

| Rule | Test | Status |
|---|---|---|
| every instruction, type entry and constant kind survives write → read → write, compared as **bytes** | `ir::binary::tests::every_instruction_survives_a_round_trip` | tested |
| the bytes are a function of the program: no host path, no timestamp, no iteration order (§7, ADR-008) | `ir::binary::tests::the_bytes_are_a_function_of_the_program`, `::the_artifact_carries_no_host_path_even_when_one_was_given` | tested |
| no two instructions or type entries share a tag, and the Phase 5 and Phase 6 ranges stay empty | `ir::binary::tests::opcodes_and_tags_are_distinct` | tested |
| `read` is total: a truncated, mis-magicked, wrong-version or single-byte-corrupted file is reported, never a panic | `ir::binary::tests::a_damaged_file_is_reported_and_never_panics` | tested |
| the option set reaches the artifact and is part of the program's identity [8.4], [8.9] | `ir::binary::tests::the_option_identity_survives_the_artifact` | tested |
| §8.1: a type id past the table, inside an entry or in a slot, result or `share` | `ir::verify::tests::a_type_id_past_the_table_is_rejected` | tested |
| §8.1: the value-edge graph is acyclic, while a `ref` to one's own record is legal | `ir::verify::tests::a_record_that_holds_itself_by_value_is_rejected`, `::a_record_holding_a_reference_to_itself_is_fine` | tested |
| §8.2: a place register does not live across a block boundary | `ir::verify::tests::a_place_register_does_not_cross_a_block_boundary` | tested |
| §8.2: a `share` place is never written [4.2] | `ir::verify::tests::a_write_to_a_share_is_rejected` | tested |
| §8.2: a selector's `through` matches the base's kind, since the two are charged differently [8.4] | `ir::verify::tests::selecting_through_the_wrong_kind_of_reference_is_rejected` | tested |
| §8.3: the slot map agrees with the slot's type, and a parameter never owns [7.2] | `ir::verify::tests::a_slot_map_that_disagrees_with_its_type_is_rejected`, `::a_parameter_marked_as_owning_is_rejected` | tested |
| §8.4: every charged event carries its charge immediately before it, and every placed charge is followed by the event it prices | `ir::verify::tests::a_site_past_the_table_is_rejected`, `ir::verify::tests::a_decimal_operation_needs_its_dynamic_charge_first`, `ir::verify::tests::a_charge_nobody_pays_for_is_rejected` | tested |
| a charge names the **row** of [8.4] it pays, and the row's pricing decides the form: flat 1, run-time only, or a copy price the text may fix | `ir::verify::tests::a_charge_must_agree_with_the_row_it_names`, `steps::tests::the_event_table_is_the_table_of_section_eight_four` | tested |
| the step table in the code is the step table in [8.4], row for row and cost for cost | `steps::tests::the_event_table_is_the_table_of_section_eight_four`, `steps::tests::every_event_is_a_row_and_every_row_but_one_is_an_event` | tested |
| every instruction is classified as charged or free, exhaustively, so a new one cannot skip the decision | `ir::verify::charged_event` (an exhaustive `match`; the compiler is the test) | tested |
| the statement, condition and procedure-entry charges match the source, statement for statement [8.4] | `tests/charges.rs::the_statement_condition_and_entry_charges_match_the_source` | tested |
| "unwinding one procedure frame | 1" [8.4] | `tests/conformance/run-strict-steps` | tested (emitted by `almbe`, not lowered — abi §12.2; mutation-tested: 8 iterations instead of 7) |
| `array [n] of T` is stored inline, and an element is a displacement from the array itself [3.1] | `tests/conformance/run-fixed-array` | tested |
| indexing a fixed-length array is bounds-checked against the `n` in its type, raising `IndexRange` [7.3] | `tests/conformance/run-fixed-array` | tested |
| a fixed-length array is a result type, read from the temporary that holds it [7.2] | `tests/conformance/run-fixed-array` | tested |
| a frame that has evaluated nothing names no expression, rather than site 0 [7.5] | `tests/conformance/run-strict-steps-report` | tested (0 is a real site index; a zeroed frame reported `evaluating: 0`) |
| a decimal compares by numeric value, so `1v5 = 1v50` [7.4, 7.1] | `tests/conformance/run-fixed-compare` | tested (was an `icmp` on the pointer: false for equal values, and ordering by address) |
| a `fixed` field, element or variable owns its limbs and is released (abi §11.1) | `tests/conformance/run-fixed-field`, `tests/conformance/run-array-elements-own` | tested (one `owns_storage` question; while it was two, a field was released by nobody) |
| an array whose elements own storage is sized and walked per element (abi §13 kind 2) | `tests/conformance/run-array-elements-own` | tested (array-ness is decided from the type `new` names, before unwrapping it) |
| a decimal operation may not write into an operand it reads (abi §11.1) | `ir::verify::tests::a_decimal_operation_needs_its_dynamic_charge_first` (its fixture needs a separate destination now) | tested (the rule rejects a dst that is also an operand) |
| a call names as many arguments as the callee declares, for either kind of callee (abi §5) | `ir::verify::signature_of` | tested (a user call had no arity check and a std call no result check) |
| a frame unwinds once: one deferred call per `defer`, and the exception in flight is kept [5.1, 8.4] | `tests/conformance/run-unwind-once` | tested |
| teardown charges spend the budget without raising (abi §7) | `tests/conformance/run-unwind-once` | tested |
| an allocation too large to price raises rather than granting budget or aborting [8.5, 8.4] | `tests/conformance/run-huge-allocation` | tested |
| `substring` clamps a long `n` instead of raising, as "not an error" says [9.4] | `tests/conformance/std` | partial (the clamp is pinned; the maximum-`int` case is not a corpus case) |
| `power` is bounded: a base of 0, 1 or -1 is answered in closed form [9.5] | `tests/conformance/run-power` | tested (`power(1, maxint)` ran 9.2e18 uncharged iterations) |
| a `ref` to an instance's own declared type crosses its signature [4.4, 7.2] | `tests/conformance/run-generic-references` | tested (a signature is interned after the instance's types are made, so it needed a second substitution pass) |
| one instance under several names, whichever is interned first [4.4] | `tests/conformance/run-generic-references` | tested (the "already known" test recognised only a match that was the last entry) |
| rounds are numbered and start at 1 [8.3] | `almrt::tests::the_first_round_is_numbered_one` | tested (the counter itself; no program can read the number until Phase 6) |
| a yield ends the round even with budget to spare, and the refresh still happens [8.3, 8.4] | `almrt::tests::a_yield_with_budget_to_spare_advances_exactly_one_round` | tested |
| a task in debt is idle for as many rounds as the debt, then runs with what is left [8.4] | `almrt::tests::a_debt_of_one_and_a_half_budgets_costs_two_rounds`, `::a_large_debt_costs_proportionally_many_rounds` | tested ([8.4] worked example; mutation-tested: advancing one round per park fails both) |
| the boundary runs all ten steps, in the order [8.3] numbers them | `almrt::sched::tests::the_boundary_runs_the_ten_steps_in_order` | tested (the expectation is transcribed by hand, not read from `Step::ALL`; mutation-tested: swapping steps 7 and 9 fails it) |
| every task parks at the boundary and they all leave in the same round [8.3] | `almrt::sched::tests::every_thread_leaves_the_gate_in_the_same_round` | tested (parties of 2..=8, repeated, because which thread crosses depends on timing) |
| the party the gate waits for can change between rounds, since steps 3 and 4 change it [8.3] | `almrt::sched::tests::the_party_can_change_between_rounds` | tested (this is why `std::sync::Barrier` is not the structure) |
| `sync()` stops the caller for the rest of the round and it resumes in the next [8.3] | `tests/conformance/run-sync` | tested (mutation-tested: a `sync` that returns without crossing stops at 5 iterations of 20) |
| `sync` is an interruption point [8.3, 8.11] | `tests/conformance/run-closed-sticky` | done (the second handler is at a `sync`, in a task that is already closing) |
| `spawn(body)` starts a task running `body`, in the round after the one it was spawned in [8.1] | `tests/conformance/run-spawn` | tested |
| new tasks are numbered by the creator's number, then by creation order [8.1] | `almrt::sched::tests::new_tasks_are_numbered_by_creator_then_creation_order`, `tests/conformance/run-spawn-order` | tested (mutation-tested: sorting by creation order alone fails both) |
| the numbering does not depend on which task spawned first [8.1, 8.7.2] | `almrt::sched::tests::the_numbering_does_not_depend_on_which_task_spawned_first` | tested (two arrival orders of one round's creations, one numbering) |
| a task's number is greater than its parent's [8.1] | `tests/conformance/run-spawn-order` | tested (a two-level tree, whose output order is the numbering) |
| buffered output is written at the boundary, in task-number order [8.3] | `tests/conformance/run-spawn-order` | tested (mutation-tested: reversing the flush order fails it; before the finishing flush went through the boundary it failed about one run in three) |
| a handle is a slot and a generation, and is never the `nil` word [8.10] | `almrt::sched::tests::a_handle_is_never_the_nil_word` | partial (the encoding; `ended`/`failed` after the task is gone is the handles slice) |
| a task over `--tasks` is numbered and then fails with `OutOfMemory`, observed by its parent at `sync` [8.1, 8.9] | `tests/conformance/run-spawn-tasks-limit` | tested (ADR-015) |
| a child's failure that nothing observes makes the exit status 1 [8.6] | `tests/conformance/run-spawn-undelivered`, `tests/conformance/run-spawn`, `tests/conformance/run-fail-two-children` | done (per failure, not one program-wide flag: the two-children case exits 1 if either observation is taken away, which a flag could not tell apart) |
| a failed task's report is written at step 8, with `failed` for `uncaught` and a `parent:` line [8.6, 7.5] | `tests/conformance/run-fail-delivered`, `tests/conformance/run-spawn`, `tests/conformance/run-fail-two-children` | partial (the run gate compares standard error, so the shape is pinned exactly; the initial task's own exception keeps [7.5]'s `uncaught`, and a task refused at birth [8.1] gets no report at all, because it never ran to capture one) |
| a pending failure is raised at the parent's next `sync` [8.6] | `tests/conformance/run-fail-delivered` | done |
| of several children failing at one boundary, the lowest-numbered takes the pending place [8.6] | `tests/conformance/run-fail-two-children` | done (one `catch` runs, not two, and the other failure is dropped by the rule rather than queued) |
| `failed(h)` and `awaitEnd(h)` observing a pending failure make it cease to be pending [8.6] | `tests/conformance/run-fail-two-children` | done (only when it is that child's: a parent with two failed children has one pending place) |
| `Deadlock` with its exact preconditions [8.6] | `tests/conformance/run-deadlock` | partial (every live task blocked in `await`/`awaitEnd`, no message pending, no ending step pending, raised in the lowest-numbered; the outside-event half is pinned only by `Parked::Outside` existing, since reads still block in place) |
| the initial task waits for what it started before the program ends [8.11] | `tests/conformance/run-spawn-order`, `tests/docs/language_reference/006-tasks-a-store-and-a-client` | done (it is marked finished before the wait, so the closure cancels what it started: a worker looping on `await` has no other way to stop) |
| a task created in the last round is still numbered at that round's boundary [8.1] | `tests/conformance/run-spawn-undelivered` | tested (a `spawn` with no `sync` after it; without the final boundary the task is neither run nor failed and the case exits 0) |
| over `--total-memory`, tasks fail in descending number order so the initial task survives (ADR-015) | `tests/conformance/run-spawn-memory-limit` | partial (a task created while the program is already at the cap is refused; failing a *running* task needs cancel, which is the ending slice) |
| `spawn` arguments are copied as a message is, and `File`/`Listener`/`publisher` are moved [8.1] | `tests/conformance/run-spawn-arg-scalar`, `tests/conformance/run-spawn-arg-graph` | partial (plain data is copied at the call and adopted at step 4; a `mailbox` argument passes as a word, and the move of a `File`, `Listener` or `publisher` is reported as not-yet-lowered) |
| a body whose first parameter is an `inbox of R` has an inbox, bound by the runtime [8.1] | `tests/conformance/run-message` | tested |
| `send` copies the objects reachable from the message at the moment of the call [8.2] | `tests/conformance/run-message-tree`, `almrt::message::tests::a_copy_takes_every_object_of_the_tree_exactly_once` | tested (mutation-tested: a shallow copy makes the receiver release the sender's objects and `alm_release`'s guard fires) |
| later changes by the sender do not affect the message [8.2] | `tests/conformance/run-message-tree` | tested (the sender writes `key := 99` after the `send`; the receiver prints 2) |
| the reachable set is a tree, so each object is copied exactly once [8.2, 7.6] | `almrt::message::tests::a_copy_takes_every_object_of_the_tree_exactly_once` | tested (the object count and the unit total, which [8.4] and [8.5] both price) |
| a sent message becomes receivable at the start of the next round [8.2] | `tests/conformance/run-message` | tested (the parent syncs twice) |
| sending to a task that has not ended succeeds, including in the round it was spawned in [8.2] | `tests/conformance/run-message` | tested (a reserved slot is a task that does not exist yet, not one that has ended) |
| messages are appended ordered by sender number then send order [8.3] | `almrt::message::tests::messages_are_appended_by_sender_number_then_send_order` | partial (the order is computed and the counters are per sender; no case yet has two senders to one receiver) |
| `receive` removes the oldest receivable message and returns true, or leaves `m` unchanged and returns false [8.2] | `tests/conformance/run-message` | partial (the true branch; the false branch is pinned only by the `if` in that case being taken once) |
| a queued message counts against the receiver's limit, and one that does not fit is discarded and fails its sender at `sync` [8.2, 8.5] | `tests/conformance/run-message-full` | tested |
| a detached message carries no handle until a boundary gives it one [8.2] | `almrt::message::tests::a_detached_object_has_no_handle_until_a_boundary_gives_it_one` | tested (0 would not do: it is a real handle) |
| `send(mb, nil)` copies nothing and is still a message [8.2] | `almrt::message::tests::copying_nil_copies_nothing` | tested |
| sending to a task that ended in an earlier round raises `DeadTask` [8.2] | — | todo (needs a task known to have ended, which is the ending slice's step 3) |
| `await` blocks until a message is receivable, and is an interruption point [8.2] | `tests/conformance/run-reply`, `tests/conformance/run-reply-order`, `tests/conformance/run-closed-sticky` | partial (it blocks; a child's failure, an owed exception and `Closed` all end the wait; `Deadlock` is the failure slice's, so an `await` nothing can satisfy and nothing will close waits through empty rounds) |
| `self(queue)` answers a `mailbox` for the task's own inbox [8.2] | `tests/conformance/run-reply-order` | done |
| `link(h)` answers a `mailbox` for a child's inbox [8.10] | `tests/docs/language_reference/006-tasks-a-store-and-a-client` | done (the example now runs to the end and exits 0, which is every ending rule of [8.11] at once) |
| the holders of Y are the tasks a link to Y was passed to at `spawn` [8.10] | `tests/conformance/run-cancel-closing` | partial (recorded at step 4 from the `mailbox` arguments, and the closure walks them; no corpus case yet cancels *through* a holder, which needs a three-task chain) |
| `spawn` raises `DeadTask` for a mailbox argument naming a marked or ended task [8.10] | — | todo (the check is at the call, against the state the round began with; no case yet) |
| every holder outnumbers what it holds, and every child its parent [8.10] | `almrt`'s debug assertions at step 4 | partial (asserted in debug builds where they are established; no test constructs a violation, since nothing a program can write would) |
| `ended(h)` and `failed(h)` answer after the child's heap is gone [8.10] | `tests/conformance/run-handle-queries` | done |
| `cancel(h)` is requested in a round and applied at step 7 [8.11] | `tests/conformance/run-cancel-closing` | done |
| the closure: a cancelled task cancels its holders and descendants, a finished one only its descendants [8.11] | `tests/conformance/run-cancel-closing` | partial (the fixpoint is implemented and distinguishes the two halves; the corpus has one child, so only the descendant half is exercised) |
| a marked task becomes closing in a wave, once its children and holders have ended [8.11] | `tests/conformance/run-cancel-closing` | partial (the wave is computed against one state and written after; no case yet has two tasks becoming closing together) |
| `Closed` is raised in a closing task at an interruption point [8.11] | `tests/conformance/run-closed-sticky`, `tests/conformance/run-closed-in-defer` | done |
| `Closed` is sticky: catching it does not clear it, and it is raised again at the next interruption point [8.11] | `tests/conformance/run-closed-sticky` | done (two handlers in one body both run, at an `await` and then at a `sync`) |
| an interruption point inside a deferred call never raises `Closed`, so clean-up can block [8.11] | `tests/conformance/run-closed-in-defer` | done (bit 2 of the task block's flags, written by generated code around the deferred-call sequence; mutation-tested: reading bit 0 alone loses the line after the clean-up's `sync`) |
| a task ended by `Closed` leaving its body counts as a normal end, and is not a failure [8.11, 8.6] | `tests/conformance/run-closed-in-defer` | done (mutation-tested: treating it as a failure writes two spurious reports and exits 1) |
| the deferred calls of the task body run last, after everything the task started has ended [8.11, 5.1] | `tests/conformance/run-end-order` | done (`alm.std.endChildren`, emitted in front of the sequence; mutation-tested: without the wait the clean-up prints first) |
| a task ends when its deferred calls have run, not when its body returns [8.11] | `tests/conformance/run-end-order` | done (finished and returned are separate marks; mutation-tested: ending on `finished` has `awaitEnd` answer before the parent's clean-up) |
| `Closed` wins over a message that is ready, and the queue is discarded [8.11] | `tests/conformance/run-closed-sticky` | partial (the check precedes the queue and discards it; no case yet has a receivable message waiting when the task becomes closing) |
| new work stops in a marked task: `spawn` raises `Closed` [8.11] | — | todo (implemented against `marked_here`; no corpus case spawns from a task that is already marked) |
| the backstop: `--grace` rounds, then the task is stopped without running its remaining deferred calls [8.11, 8.9] | `tests/conformance/run-grace-counter` | done (mutation-tested: an empty step 2 hangs the case, which is the hang the backstop exists against) |
| the grace counter advances only at a boundary at which the task is closing *and ran* [8.11] | `almrt::tests::the_grace_counter_counts_only_the_rounds_a_closing_task_ran` | partial (the rule, including `--grace 0` and the repaying case; no corpus case puts a closing task into budget debt, which needs an operation priced above a whole budget) |
| a task stopped by the backstop runs none of its remaining deferred calls [5.1, 8.11] | `tests/conformance/run-grace-counter` | done (the spinner's `defer` would print, and the case's expected output does not contain it) |
| the grace budget: a clean-up blocked while closing is given `Timeout` [8.11] | `tests/conformance/run-grace-time` | partial (the budget, the `Timeout` and its stickiness; `--grace-time 0` so the case does not race the clock, and [8.7]'s record of the expiry as a timer event is Phase 7's) |
| a deferred call that raises and catches its own exception does not replace the one leaving the frame [5.1] | `tests/conformance/run-defer-catches` | done (mutation-tested: without the frame's own copy of `inflight`, the caller's `Fizz` handler runs two frames from the `raise` that was caught) |
| `disown(h)`: the failure is never pending and does not affect the exit status [8.10] | `tests/conformance/run-fail-disowned` | done (including a `disown` in the round of the `spawn`, whose slot step 4 has not filled: the flag had nowhere to go and was silently lost) |
| `awaitEnd(h)` blocks, and raises the child's failure unless disowned [8.10] | `tests/conformance/run-handle-queries`, `tests/conformance/run-grace-counter` | partial (it blocks, answers, and ends when the backstop ends the child; `Closed` at this interruption point is in, but no corpus case has `awaitEnd` raise a failing child's exception) |
| a `mailbox` reaches another task only as a `spawn` argument [8.2] | `tests/conformance/run-reply-order` | partial (the checker rejects a `mailbox` in a message type; the holder recording [8.10] is the handle slice) |
| `replyTo(queue)` and `replyTo(queue, n)`; `n` less than 1 raises `NegativeSize` [8.2] | `tests/conformance/run-reply` | partial (both forms work and the runtime raises; no corpus case writes an `n` below 1) |
| `answer(r, m)` sends to the task that made the reply and uses up one answer [8.2] | `tests/conformance/run-reply` | done |
| once no answers are left, `answer` through any copy raises `DeadTask` [8.2] | `tests/conformance/run-reply-used-up` | done |
| a round's answers are taken in answering-task-number then send order, the rest discarded with `DeadTask` owed [8.2] | `tests/conformance/run-reply-used-up` | partial (the count is spent at the boundary in that order and the surplus is discarded with `DeadTask` owed; no case yet has two *tasks* answering one reply in one round, which needs a reply to reach a second task) |
| a `reply` travels inside a message and is copied by identity [8.2] | `tests/conformance/run-reply` | done |
| `newView(pub, v)` makes a pair and assigns both ends [8.12] | `tests/conformance/run-view-publish` | done |
| a published version becomes visible at step 6, not at the call [8.12, 8.3] | `tests/conformance/run-view-publish` | done (the `version` read before the `sync` is 0; a runtime that published at the call would print 1) |
| version numbers count visible versions, from 1 [8.12] | `tests/conformance/run-view-publish`, `tests/conformance/run-view-last-wins` | done |
| several publishes in one round make one version, the last [8.12] | `tests/conformance/run-view-last-wins` | done (both halves: the number is 1, not 3, and the value is the last, not the first) |
| `publish` snapshots, so the owner may go on changing its own copy [8.12] | `tests/conformance/run-view-readonly` | done |
| a write through a reference into a version raises `ReadOnly` [8.12] | `tests/conformance/run-view-readonly` | done (no static check: the backend emits the test in front of every write through a reference) |
| `latest(v)` answers the current version, or `nil` before the first [8.12] | `tests/conformance/run-view-publish`, `tests/conformance/run-view-reader` | done |
| `version(v)` answers the number as a `Version`, 0 if there is none [8.12] | `tests/conformance/run-view-publish` | done |
| `awaitChange(v, seen)` blocks until the number is above `seen` [8.12] | `tests/conformance/run-view-reader` | done (the reader wakes twice and the number it is given matches the value it then reads) |
| a reader woken by the last publish sees that version; its next `awaitChange` raises `DeadTask` [8.12] | `tests/conformance/run-view-owner-ends` | done (the order is the rule: a newer version is answered even once the owner has ended) |
| `ended(v)` is true once the owner has ended, and the last version stays readable [8.12] | `tests/conformance/run-view-owner-ends` | done |
| `share Name: T is expr;` is built before round 1 and readable from `start` [4.2] | `tests/conformance/run-share-order`, `tests/docs/language_reference/012-shared-data` | done |
| shared values are built in declaration order, and an initializer may read an earlier one [4.2] | `tests/conformance/run-share-order` | done (the second share is the first doubled; built in the other order it would read zeros) |
| every object in the shared region is read-only, and a write to one raises `ReadOnly` [4.2] | `tests/docs/language_reference/012-shared-data` | done (the same prefix mark and the same emitted check as a version's, abi SS12.5) |
| every task reads one shared value without copying it, at no cost to its live size [4.2] | `tests/conformance/run-share-shared` | done |
| an initializer's result is copied with sharing and cycles preserved [4.2] | `almrt::share::tests::the_same_object_reached_twice_is_copied_once` | partial (the walk carries a visited map and the test pins it; no *program* can build an aliased graph, since a `tap` is refused in a shared type and owners cannot alias [7.6], so the rule is unobservable from source) |
| the write, task, handle and view operations raise `BadContext` in an initializer [4.2] | `tests/conformance/run-share-context` | partial (a write, `sync` and `newView`, and the whole task group is guarded; `Net`, `sleep` and `sleepRounds` do not exist yet) |
| `open` for reading is allowed in an initializer and `open` for writing is not [4.2] | — | todo (the mode is what the guard reads, so the refusal is by mode and not by name; no case opens a file in one) |
| an exception leaving an initializer ends the program with status 1 before round 1 [4.2] | `tests/conformance/run-share-fails` | done (and the report gives `(initialization of Module::Name)` in place of the task number) |
| an initializer's own limits are `--init-steps` and `--init-memory`, and the region's is `--shared-memory` [4.2, 8.9] | — | todo (the limits are set in `almrt::begin_initializer` and the region counted in `almrt::share`; no corpus case exceeds one) |
| a `view` passes to another task as a `spawn` argument and in a message [8.12] | `tests/conformance/run-view-reader` | partial (the `spawn` argument, with the holder recorded; no corpus case sends a view inside a message, though descriptor kind 4 records the holder for one) |
| the `publisher` moves only as a `spawn` argument, and the view's owner moves with it [8.12, 8.1] | `tests/conformance/run-view-owner-ends` | done (the child publishes through the moved end and its ending is what ends the view) |
| `latest` charges the reader the version's full reachable size [8.12 (b)] | `tests/conformance/run-view-charge` | done (mutation-tested: an uncounted `latest` prints `read it`) |
| `publish` charges the owner, and two publishes in a round are both charged [8.12 (a)] | `tests/conformance/run-view-charge` | partial (the owner is charged and refused over its limit; no case holds two snapshots across one round at the edge of the limit) |
| after the owner ends, a `view` costs 1 plus its last version to every holder [8.12 (d)] | `almrt::view::tests::ending_an_owner_charges_every_other_holder_one_plus_the_last_version`, `tests/conformance/run-view-owner-ends` | partial (the charge is made at the boundary and a holder over its limit is owed `OutOfMemory`; no corpus case is over the limit at that moment) |
| `Closed` wins over a changed version at `awaitChange` [8.11, 8.12] | `almrt::view::tests::a_newer_version_is_answered_even_once_the_owner_has_ended` (the ordering; the `Closed` check precedes the view in `sched.rs::await_change`) | partial (the order is in the code and `run-closed-sticky` covers the same precedence at `await`; no case has a cancelled reader with a version waiting) |
| `newView`, `publish` and `awaitChange` raise `BadContext` in a `share` initializer [8.12] | — | todo (pseudo-task 0 does not exist yet; the `share` slice) |
| a version's storage is reclaimed when the last reader drops its reference [8.12] | — | todo (given back at process exit instead; releasing a read-only object is a no-op, so nothing tells the runtime when the last reader is done -- abi SS12.5) |
| output is buffered until the end of the round [8.3] | `tests/conformance/run-read-line` (the prompt reaches the file before the echo) | tested |
| `readLine` gives the next line without its terminator, and `nil` at end of input [9.2] | `tests/conformance/run-read-line` | tested |
| input takes effect at a round boundary, so a read parks first [8.3 step 9] | `almrt::tests::a_yield_with_budget_to_spare_advances_exactly_one_round` (the boundary it crosses; read_line in almrt/src/stdlib.rs is the caller) | partial (the crossing is unobservable to a program in Phase 4: no round number is readable, and the budget refresh is one a charge would also do) |
| the round boundary runs steps 1-10 in order [8.3] | — | todo (steps 2-8 and 10 need more than one task; Phase 6) |
| the artifact's bytes are a function of the source: same twice, and the same from a different directory (ADR-008) | `tests/artifact.rs::the_artifact_is_a_function_of_the_source` | tested |
| a corpus artifact reads back, verifies, and re-serializes to the same bytes (§7, §8) | `tests/artifact.rs::the_artifact_is_a_function_of_the_source` | tested |
| the option values are part of the program's identity, so a different `--steps` is a different artifact [8.4] | `tests/artifact.rs::the_artifact_carries_the_options_that_shaped_it` | tested |
| §8.5: one terminator per block, existing targets, distinct labels | `ir::verify::tests::a_block_without_a_terminator_is_rejected`, `::an_instruction_after_a_terminator_is_rejected`, `::a_branch_to_a_label_no_block_has_is_rejected`, `::two_blocks_with_one_label_are_rejected` | tested |
| §8.5: `try` regions nest, agree at every join, and are closed at a return | `ir::verify::tests::a_region_left_out_of_order_is_rejected`, `::a_block_reached_with_two_different_region_stacks_is_rejected`, `::a_region_still_open_at_a_return_is_rejected` | tested |
| §8.5: the nameless handler is last [5.2] | `ir::verify::tests::a_nameless_handler_that_is_not_last_is_rejected` | tested |
| §8.6: a call's target and a `raise`'s exception exist; `main` names a module | `ir::verify::tests::a_call_to_a_procedure_that_does_not_exist_is_rejected`, `::an_undeclared_exception_is_rejected`, `::a_main_module_that_is_not_in_the_program_is_rejected` | tested |
| §6.2: a snippet has no line break, no double space and no outer space | `ir::verify::tests::a_snippet_with_a_line_break_is_rejected`, `::a_snippet_that_is_not_collapsed_is_rejected` | tested |
| a `fixed` constant has one spelling per value (§7) | `ir::verify::tests::a_fixed_constant_with_a_leading_zero_is_rejected` | tested |
| a verified program, written and read back, still verifies and still writes the same bytes | `ir::verify::tests::the_fixture_survives_the_artifact` | tested |
| `reraise` appears only where an exception is in flight (§8.5) | — | todo |
| the step charges a lowering emits match the table of [8.4], event for event | — | todo |

## Lowering (`almc0::lower`) — Phase 3

| Rule | Test | Status |
|---|---|---|
| every corpus program that compiles lowers to an IR the verifier accepts | `tests/lowering.rs::every_program_that_compiles_lowers_to_a_valid_ir` | tested |
| `new` yields an owning reference of the right type, and its argument is checked [7.6] | `check.rs::new_yields_an_owning_reference_of_the_right_type` | tested |
| the type graph holds the types a `new` denotes, even when written nowhere else | `check.rs::new_yields_an_owning_reference_of_the_right_type` | tested |
| an element of a shared **reference** is assignable, failing with `ReadOnly` at run time; a shared **value** type is refused statically [4.2] | `check.rs::an_element_of_a_shared_reference_is_assignable_and_fails_at_run_time` | tested |
| an argument whose type is not the parameter's is converted into a temporary, not aliased [7.2, 7.6] | `tests/lowering.rs` (the `tap` parameter given a `ref`) | tested |
| a snippet is the statement's source text, collapsed to one line (§6.2) | `ir::verify::tests::a_snippet_with_a_line_break_is_rejected` + lowering | tested |
| a `chargedyn` names both operands of a `fixed` add, subtract, multiply or divide (§3.8) | `ir::binary::tests::every_instruction_survives_a_round_trip`, `tests/golden/conformance__lower-rounding.ir` | tested |
| a `chargedyn`'s operands must be the ones the instruction it pays for uses (§3.8) | `ir::verify::tests::a_dynamic_charge_must_name_the_operands_it_pays_for` | tested |
| a `fixed` constant that is a negative zero is rejected (§7) | `ir::verify::tests::a_negative_zero_constant_is_rejected` | tested |
| an option set that does not parse is a read error, not default options [8.4, 8.9] | `ir::binary::tests::an_option_set_that_does_not_parse_is_rejected` | tested |
| a deferred call's argument temporaries live until the frame exits [5.1] | `tests/lowering.rs::a_deferred_calls_arguments_are_not_released_before_it_runs` | tested |
| a `ref` or `tap` names a record or a fixed-length array, never a scalar or another reference [3.2, §8.1] | `check.rs::a_reference_names_a_record_or_a_fixed_length_array`, `check.rs::a_reference_to_a_record_or_a_fixed_length_array_is_accepted` | tested |
| a charge for a row whose instruction is reserved for a later phase is rejected (§3.9) | `ir::verify::tests::a_charge_for_a_reserved_row_is_rejected` | tested |
| a procedure parameter and a value parameter never match in a generic signature [4.4, 7.2] | `tests/conformance/check-generic-instances` | tested |
| a procedure parameter is called like any procedure, and can be passed on to another [7.2] | `tests/conformance/run-procedure-parameters`, `tests/docs/guide/030-8-2-procedure-parameters` | tested |
| a call through a procedure parameter matches the shape the address was taken with [7.2] | `verify.rs` — the rule itself, against the IR's `proc` type | tested |
| taking a procedure's address is free; the call through it is charged as entering one [7.2, 8.4] | `verify.rs::charged_event`, `charges.rs::the_statement_condition_and_entry_charges_match_the_source` | tested |
| lowering never refuses in silence: a `failed` with no diagnostic is an internal error | `tests/lowering.rs::every_program_that_compiles_lowers_to_a_valid_ir` | tested |
| a `share` is read as `shared m k`, where `k` is its position in its module's declaration order [4.2] | `tests/lowering.rs::a_share_is_read_by_its_index_and_a_constant_is_folded` | tested |
| a module's own `share`, read without qualification, is the same instruction [4.1] | `tests/lowering.rs::a_share_is_read_by_its_index_and_a_constant_is_folded` | tested |
| a constant is folded into the constant table, with its own scale, and reaches no place [4.1, 7.4] | `tests/lowering.rs::a_share_is_read_by_its_index_and_a_constant_is_folded` | tested |
| a `share` initializer is lowered as a procedure with one `return`, charged an entry and a statement [4.2, 8.4] | `tests/charges.rs::the_statement_condition_and_entry_charges_match_the_source` | tested |
| a `share` initializer's expression is checked against the declared type [4.2] | `check.rs::a_share_initializer_is_checked_against_its_declared_type`, `check.rs::a_call_in_a_share_initializer_is_checked` | tested |
| a non-variable argument is permitted, and copied into a temporary [7.2] | `check.rs::a_constant_may_be_passed_as_an_argument` | tested |
| a refusal with no span of its own is still reported, rather than exiting 0 having written nothing | `tests/lowering.rs::every_program_that_compiles_lowers_to_a_valid_ir` | tested |
| `new`, a string literal and `new(array of T, n)` with a constant `n` charge a folded copy price [8.4] | `tests/lowering.rs::an_allocation_is_charged_the_copy_price_of_what_it_creates` | tested |
| a computed allocation length charges `chargedyn copy` over the length, not a graph (§3.8) | `tests/lowering.rs::an_allocation_is_charged_the_copy_price_of_what_it_creates` | tested |
| the byte row applies to an allocation's price, not only to a declared array's size [8.4] | `tests/lowering.rs::an_allocation_is_charged_the_copy_price_of_what_it_creates` | tested |
| there is no safepoint instruction: the budget is tested at the charge [8.4] | — (nothing to test; the instruction is gone) | n/a |
| textual-IR golden snapshots for the doc corpus | `tests/golden.rs::the_ir_of_every_corpus_program_matches_its_snapshot` | tested |
| a `tap R` argument may be given to a `ref R` parameter, checked once at the call (A-010) | `check.rs::a_reference_and_its_tap_form_pass_to_each_others_parameter`, `tests/lowering.rs` | tested |
| a converted argument goes into a **borrowing** temporary, which the release walk skips (A-010) | `ir::verify::tests::a_parameter_marked_as_owning_is_rejected` | tested |
| a procedure may return one of its reference arguments, as a `tap` [7.2] | `tests/docs/guide/036-10-modules`, `tests/docs/language_reference/016-hiding-a-library-name` | tested |
| a `try` is a region with a handler table keyed by **name**, not by position; both names of one `catch` share a target; a predefined exception is spelled with an empty module [5] | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes`, `tests/conformance/lower-exceptions` | tested |
| a nested `try` is a region of its own, entered and left inside the enclosing one [5] | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes` | tested |
| a handler runs **outside** the region it belongs to: it neither enters nor leaves it (§8.5) | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes`, `ir::verify::tests::a_block_reached_with_two_different_region_stacks_is_rejected` | tested |
| the failure edge is not a branch in the block graph; lowering emits no edge to a handler (§3.6) | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes` | tested |
| a bare `raise` in a handler re-raises; a named one carries its module [5] | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes` | tested |
| one `deferrec` per `defer` statement, binding a variable argument to its **place** so the call reads it when it runs [5.1] | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes` | tested |
| `defer` cannot appear inside a `while` [5.1] | `check.rs::exit_and_next_need_a_loop_and_defer_may_not_be_in_one` | tested |
| lowering emits **no** release of the frame's owners before `ret`; the deferred calls run first and keep what they refer to reachable [5.1] (§3.5) | `tests/lowering.rs::try_defer_and_raise_lower_to_the_shapes_the_spec_fixes` | tested |
| the records run in reverse order, and the frame leaves with the exception from the last one that failed [5.1] | — | todo (`almrt`) |
| `reraise` appears only where an exception is in flight (§8.5) | — | todo |
| `borrows` is set exactly where `owns_references` is true and `owns` is false: not on an `int` parameter, not on a `tap` (§4) | `ir::verify::tests::a_parameter_marked_as_owning_is_rejected` | tested |
| reaching a field or element through a `tap` is charged 1 step, immediately before the dereference; through a `ref` it is free [8.4, 7.6] | `ir::verify::tests::a_tap_dereference_needs_its_one_step_charge_first`, `tests/lowering.rs` | tested |
| converting a `tap` argument to a `ref` parameter is charged 1 step (A-010) | `ir::verify::tests::a_tap_dereference_needs_its_one_step_charge_first` | tested |
| a byte-valued expression is computed in `int` temporaries and narrowed once, at the write [7.3] | `tests/lowering.rs::byte_narrowing_is_checked_and_a_call_result_takes_selectors`, `tests/conformance/lower-byte-and-selectors` | tested |
| a narrowing copy into a `byte` place is guarded by a `bytecheck` on its **source**, immediately before; a widening one is not [7.3] | `ir::verify::tests::narrowing_into_a_byte_place_needs_its_check`, `tests/lowering.rs` | tested |
| `byte` assignment raises `Overflow` outside 0 to 255 and never wraps [7.3] | — | todo (`almbe`) |
| a call's result takes field and index selectors; a reference result is followed, a record or array result read from the temporary [6] | `tests/lowering.rs::byte_narrowing_is_checked_and_a_call_result_takes_selectors` | tested |
| a selection from a call cannot be the target of `:=` [6] | the grammar: a target is a designator | tested |
| an owning temporary is released at the end of its statement, a condition's where the condition is consumed (A-011) | `tests/lowering.rs::byte_narrowing_is_checked_and_a_call_result_takes_selectors` | tested |
| `release` empties its place, so releasing twice frees once (§3.2, A-011) | — | todo (`almbe`) |
| a frame slot that *is* an aggregate is walked in place at the return, not released as a reference (abi §7, §4 kind 3) | `tests/conformance/run-generic-instances`, `tests/docs/language_reference/010-modules`, `almrt::tests::releasing_an_array_of_owners_frees_every_element` | tested |
| a call to a procedure with a result names a place to put it (abi §5) | `verify.rs` — the rule itself; `tests/docs/language_reference/010-modules`, whose `void` call discards a result | tested |
| every symbol `abi.md` §7 lists is declared in the emitted module | `almbe::llvm::preamble` — `debug_assert_eq!` on the two lists | tested |
| `IndexRange`, `NilReference` and `StaleTap` are carried by `field` and `elem`, each with a site, so [7.5] can print the expression that failed | `tests/lowering.rs` (every `field` and `elem` carries `@n`) | tested |

| the predefined exceptions are [7.5]'s table, in its order, read from the reference | `exception::tests::the_predefined_exceptions_are_the_ones_the_reference_lists_in_its_order` | tested |

## The runtime ABI (`documentation/abi.md`) — Phase 3b

| Rule | Test | Status |
|---|---|---|
| the task block's fields and offsets are the ones the document gives (§2) | `abi::tests::the_task_block_matches_the_document` | tested |
| the frame header is three words, so the slots stay word-aligned (§3) | `abi::tests::the_frame_header_is_three_words_and_the_slots_follow` | tested |
| generated code calls these entry points and no others (§7) | `abi::tests::every_entry_point_is_in_the_document_and_nothing_else_is` | tested |
| the slot kinds are the numbers the generated data carries (§4) | `abi::tests::the_slot_kinds_are_the_documented_numbers` | tested |
| an owning slot and a borrow never collapse: releasing a borrow frees the caller's object [7.2, 7.6] | `abi::tests::an_owning_slot_and_a_borrow_never_collapse` | tested |
| a status is two values; the exception's identity is in the in-flight record (§6, ADR-006) | `abi::tests::a_status_is_two_values` | tested |
| a name is mangled as `alm.<module>.<name>`, with no type encoding [4.1] | `abi::tests::a_mangled_name_is_the_qualified_name_and_nothing_more` | tested |
| the emitted module is `.ll` LLVM will take — `llvm-as` is the grammar, not a second parser | `almbe emit::every_program_almbe_emits_assembles` | tested |
| a procedure returns a status and writes its result through `%out` (§5) | `almbe emit::the_module_scaffolding_assembles` | tested |
| every argument is a pointer to a place, never a copy, because a variable argument is a true alias [7.2] | `almbe emit::every_program_almbe_emits_assembles` | tested |
| `%out` is null for a procedure with no result (§5) | `almbe emit::every_program_almbe_emits_assembles` | tested |
| every call is followed by a test of the status and a branch; no `invoke`, no landing pad (§6, ADR-006) | `almbe emit::every_program_almbe_emits_assembles` | tested |
| `int` arithmetic raises `Overflow` rather than wrapping, so each operation is checked [7.3] | `almbe emit::every_program_almbe_emits_assembles` | partial |
| a parameter is stored into its frame word, so the frame describes itself to the release walk (§3.1) | `almbe emit::the_module_scaffolding_assembles` | tested |
| a record is inline wherever it is written — a local, a field, an element; only a `ref` to one is a pointer (§3.1) | `almbe emit::every_program_almbe_emits_assembles`, `tests/conformance/run-records` | tested |
| a field is reached by word offset, computed from the field *types*; the IR's offsets are units and differ for `byte` (§13.2) | `tests/conformance/run-records`, `tests/docs/guide/033-10-modules` | tested |
| a type descriptor is emitted per type, and a record holding a `ref` to its own type terminates (§13) | `tests/conformance/run-records` | tested |
| a member table is named after the descriptor that owns it, so a self-referential record does not emit the name twice (§13) | `tests/conformance/run-records` | tested |
| a record result is returned by value through `%out`, so a whole record has a slot type (§5, [4.2]) | `almbe emit::every_program_almbe_emits_assembles` | partial |
| the call site is recorded before the call, because the callee cannot know the caller's (§3, [7.5]) | — | todo |
| one step per frame unwound, charged on the exit path (§6, [8.4]) | — | todo |
| a `try` region is not a run-time object: `tryenter` and `tryleave` emit nothing (§6.2) | `almbe emit::a_failure_inside_a_try_dispatches_to_its_region` | tested |
| a failure inside a `try` goes to that region's dispatch, not out of the frame [5.2] | `almbe emit::a_failure_inside_a_try_dispatches_to_its_region` | tested |
| a region reachable only *through* a handler is still a region: a `try` whose body always raises leaves no ordinary edge out of the body (§6.2, §8.5) | `ir::regions::tests::a_region_reachable_only_through_a_handler_is_still_found`, `tests/conformance/run-int-arithmetic` | tested |
| an unmatched exception chains to the enclosing region, then out of the frame (§6.2) | `almbe emit::a_failure_inside_a_try_dispatches_to_its_region` | tested |
| a handler naming no exception catches whatever is in flight and must be last [5.2] | `almbe emit::a_failure_inside_a_try_dispatches_to_its_region` | tested |
| a bare `raise` is a branch and nothing else, keeping the original record [5.1], A-003 | `almbe emit::a_failure_inside_a_try_dispatches_to_its_region` | tested |
| a `byte` write raises `Overflow` outside 0 to 255, and the check is at the write so one expression narrows once [7.3] | `tests/conformance/lower-byte-and-selectors` | tested |
| an index is bounds-checked against the length in the object's prefix, raising `IndexRange` [7.3] | `almbe emit::every_program_almbe_emits_assembles` | partial |
| a `tap` is one word, `(handle << 32) | generation`, and not a pointer (§11) | `tests/conformance/run-stale-tap` | tested |
| taking a tap reads the handle out of the object's prefix; reaching through one is a table lookup and a compare, charged one step (§11, [8.4]) | `tests/conformance/run-stale-tap` | tested |
| a `tap` argument given to a `ref` parameter is checked once, at the call (A-010, [8.4]) | `almbe emit::every_program_almbe_emits_assembles` | partial |
| a computed-length allocation is charged the copy price of the object it creates, over the length and the element type [8.4] | `tests/conformance/lower-allocation` | tested |
| the deferred calls run in reverse order of recording, on every exit, before the owners are released [5.1] | `tests/conformance/run-defer` | tested |
| a variable argument of a deferred call is bound by reference, so the call sees its value when it runs [5.1] | `tests/conformance/run-defer` | tested |
| a `defer` that was never reached records nothing and runs nothing [5.1] | `tests/conformance/run-defer` | tested |
| a case's `options` are part of its artifact, so the IR snapshot is taken with them, not with the defaults (ir §2, [9.3]) | `almc0 golden::the_ir_of_every_corpus_program_matches_its_snapshot` | tested |
| the exception numbering is predefined-then-declared, in module and declaration order (§6.1) | `abi::tests::exception_ids_are_the_predefined_table_then_the_declared_ones_in_order` | tested |
| `div` and `mod` are Euclidean, with `DivideByZero` checked first [7.3] | `tests/conformance/run-int-arithmetic` | tested |
| the smallest `int` divided by `_1` raises `Overflow`; `mod` there is 0, not an overflow [7.3] | `tests/conformance/run-int-arithmetic`, `consts.rs::euclidean_handles_the_min_int_case` | tested |
| a handler runs outside its own region and inside the enclosing one (ir §3.6) | `regions::tests::a_handler_runs_outside_its_own_region_and_inside_the_enclosing_one` | tested |
| a block's entry stack is not the stack at every instruction in it (ir §8.5, abi §6.2) | `regions::tests::the_entry_stack_of_a_block_is_the_stack_before_its_first_instruction` | tested |

## The runtime and the whole chain (`almrt`) — Phase 4

| Rule | Test | Status |
|---|---|---|
| a program compiles, links and runs, giving the answer its manifest states | `almbe run::every_program_that_builds_gives_the_answer_its_manifest_states` | tested |
| an uncaught exception prints the [7.5] report to **standard error** and exits 1 | `tests/conformance/run-report` | tested |
| the report names the procedure, the task, the failing expression and the call chain [7.5] | `tests/conformance/run-report` | tested |
| the report record is captured at the raise, before any frame is popped (ir §6.3) | `tests/conformance/run-report` | tested |
| output is buffered and reaches the file at a round boundary [8.3], [9.3] | `tests/conformance/run-file-task-end` | tested |
| buffers are written in the order the files were opened, not in table order [9.3] | `file::tests::buffers_are_written_in_the_order_the_files_were_opened` | tested |
| `open` takes `ModeRead`, `ModeWrite` (truncate or create) or `ModeAppend` [9.3] | `tests/conformance/run-files` | tested |
| `close` flushes buffered output [9.3] | `tests/conformance/run-files` | tested |
| `stdin()`, `stdout()`, `stderr()` are this task's handles, and `write(s)` means `write(stdout(), s)` [9.3] | `tests/conformance/run-files` | tested (the bare form is written bare there, and the manifest separates the streams) |
| a `File` is a handle and a generation, so a closed one stays distinguishable after its slot is reused (abi §11) | `tests/conformance/run-file-closed` | tested |
| using a file after `close` raises `IOError`; using `nil` raises `NilReference` [9.3] | `tests/conformance/run-file-closed` | tested |
| `readBytes(f, n)` answers up to `n` bytes, or `nil` at end of file [9.3] | `tests/conformance/run-file-bytes` | tested |
| `writeBytes(f, a)` writes the elements of a `ref array of byte` [9.3] | `tests/conformance/run-file-bytes` | tested |
| a `byte` occupies a word in a slot and is accessed as one byte everywhere [7.3], abi §5 | `tests/conformance/run-byte-alias` | tested |
| a `byte` array element passed as an argument is a true alias of that one byte [7.2] | `tests/conformance/run-byte-alias` | tested |
| `readBytes(f, n)` does not reserve `n`: "up to `n` bytes" of a short file is a short array [9.3] | `tests/conformance/run-file-bytes` | tested |
| `close(f)` writes `f`'s buffer and no other file's, since a close is not a round boundary [9.3] | `file::tests::closing_one_file_does_not_flush_another` | tested |
| `close` of a stream with nothing buffered reports no failed write [9.3] | `file::tests::closing_a_stream_with_an_empty_buffer_is_not_a_failed_write` | tested |
| text and byte operations on one file may be mixed [9.3] | `tests/conformance/run-file-bytes` | tested |
| `exists`, `delete`, `rename`, `mkdir` work on paths, and `delete` of an absent path is `FileNotFound` [9.3] | `tests/conformance/run-file-paths` | tested |
| `mkdir` of a path that exists already is `IOError` [9.3] | `tests/conformance/run-file-paths` | tested |
| `list(path)` is sorted by code point, without `.` and `..` [9.3] | `tests/conformance/run-file-paths` | tested |
| `open` of a missing file is `FileNotFound`, not `IOError` [9.3], [7.5] | `file::tests::a_missing_file_is_file_not_found` | tested |
| a failed write reaches the next operation on that file, or `close`, once [9.3] | `file::tests::a_failed_write_is_owed_to_one_later_operation` | tested |
| more open files than `--handles` allows raises `IOError`; a closed file does not count [9.3] | `file::tests::more_open_files_than_handles_allows_is_io_error` | tested |
| a task's files are closed, in the order opened, when the task ends [9.3] | `file::tests::the_task_ending_flushes_and_closes_every_file` | tested |
| a read with a time limit raises `Timeout` if nothing arrives [9.3] | `file::tests::readiness_tells_a_silent_source_from_one_with_a_byte_waiting` | partial (the raise rests on the readiness test; no corpus source stays open and silent) |
| a negative time limit raises `NegativeSize` [9.3] | `tests/conformance/run-file-timeout` | tested |
| a byte that crosses the boundary costs one step (A-014, [9.3]) | `file::tests::every_byte_written_costs_a_step` | tested |
| the object table is bounded by `--memory`, not by `--handles` [8.4], [8.9] | `tests::the_object_table_is_bounded_by_memory_and_not_by_handles` | tested |
| a deferred call to a `std` procedure the runtime supplies is declared, not just named (abi §12) | `tests/docs/guide/032-9-3-deferred-calls` | tested |
| `write`, `writeLine`, `writeErr`, `writeErrLine` [9.2] | `tests/docs/guide/021-1-two-small-programs` | partial |
| a `proc start` exits 0; an `int start` exits with its value [9.1] | `almbe run::every_program_that_builds_gives_the_answer_its_manifest_states` | tested |
| a `return` outside 0 to 255 in `start` raises `Overflow` at the `return` [9.1] | — | todo |
| the options of [8.9] are read from the section `almbe` baked in, not from a switch | `abi::tests::the_options_section_matches_the_document` | partial |
| the task block's offsets are the ones compiled code uses (abi §2) | `almrt` compile-time assertions | tested |
| a frame's storage joins the live size at entry and leaves it at exit [8.5.1] | — | todo |
| an allocation past the limit raises `OutOfMemory` and answers null [8.5] | `tests/conformance/run-out-of-memory` | tested |
| the report of a failed allocation names the allocation itself, not the statement around it [7.5] | `tests/conformance/run-out-of-memory` | tested |
| a frame refused for want of memory is not on the frame list, so its report has no chain [8.5.1], (§3) | `tests/conformance/run-out-of-memory` | partial |
| a release frees the object, moves its generation on and uncounts its units [7.6] | `almrt::tests::releasing_a_record_frees_what_it_owns_depth_first` | partial (the generation needs `StaleTap`) |
| releasing a record frees what it owns, depth first and in field order, and answers how many [7.6], [8.4] | `almrt::tests::releasing_a_record_frees_what_it_owns_depth_first` | tested |
| a borrowing member is never released: freeing it would free an object its owner still holds [7.2, 7.6] | `almrt::tests::a_borrowing_member_is_not_released` | tested |
| a fresh object's payload comes back zeroed, so an `int` field reads 0 and a `ref` field reads `nil` [7.6] (abi §11) | `almrt::tests::a_fresh_object_is_zeroed`, `tests/conformance/run-array-of-refs` | tested |
| releasing a `ref array` whose elements own references walks every element by the one-row element table, in index order [7.6] (abi §13 kind 2) | `almrt::tests::releasing_an_array_of_owners_frees_every_element`, `tests/conformance/run-array-of-refs` | tested |
| `release` empties its place and releasing `nil` frees nothing, so release is idempotent (ir §3.4) | `almrt::tests::releasing_a_record_frees_what_it_owns_depth_first` | tested |
| an object's payload in bytes and its size in units are different questions; a `byte` is an eighth of a unit [8.4] | `almrt::tests::an_arrays_shape_follows_the_unit_table` | tested |
| an array's `units` in its descriptor is the units of **one** element, so `1 + n × size(T)` prices an array of records as records [8.4] (§13) | `almrt::tests::an_arrays_shape_follows_the_unit_table`, `tests/conformance/run-array-of-refs` | tested |
| a record's size is a property of its type, so the descriptor carries it and the length at the call site is 0 (§13) | `almrt::tests::releasing_a_record_frees_what_it_owns_depth_first` | tested |
| a `tap` does not keep its object alive, and reaching through it after the release raises `StaleTap` [7.6] | `tests/conformance/run-stale-tap`, `almrt::tests::a_released_handle_is_reused_and_its_generation_moves_on` | tested |
| a released handle is reused, so the generation is what separates its occupants (§11) | `almrt::tests::a_released_handle_is_reused_and_its_generation_moves_on`, `tests/conformance/run-stale-tap` | tested |
| a tap of `nil` is 0 and dereferences to null without raising: that is `NilReference`'s question (§11) | `almrt::tests::the_tap_of_nil_is_zero_and_raises_nothing` | tested |
| a deferred call that fails replaces the exception already on its way out, and the remaining records still run [5.1] | `tests/conformance/run-defer` | partial (the replacement is not pinned) |
| `len(a)` for any array, read from the object prefix; `nil` raises `NilReference` [9] | `tests/conformance/run-library` | tested |
| `ord`, `chr` with `InvalidCharacter` outside the code points [9] | `tests/conformance/run-library` | tested |
| `intStr`, `charStr`, `strInt` and [9.2]'s number text: digits, an optional `-`, leading zeros, no `+` | `tests/conformance/run-library` | tested |
| `strInt` raises `FormatError` on text that is not a number and `Overflow` on one out of range [9.2] | `tests/conformance/run-library` | partial (`Overflow` is not pinned) |
| `readLine()` answers the line without its terminator, or `nil` at end of input [9.2] | `tests/docs/guide/022-1-two-small-programs` | tested |
| text is UTF-8 and the encoding happens at the edges; bytes read as text that are not valid UTF-8 raise `BadEncoding` [9.2], [7.5] | `text::tests::bytes_that_are_not_utf8_are_bad_encoding` | tested |
| text written that holds a value which is not a Unicode code point raises `BadEncoding` [7.5] | `text::tests::a_char_that_is_not_a_code_point_is_bad_encoding_on_the_way_out` | tested |
| `args()` answers the command line without the program name, as a `ref array of String` [9.1] | `tests/conformance/run-args`, `stdlib::tests::args_skips_the_program_name_and_copies_each_time` | tested |
| each task gets its own copy of the arguments, so two calls are two objects [9.1] | `tests/conformance/run-args`, `stdlib::tests::args_skips_the_program_name_and_copies_each_time` | partial (one task; the per-task part needs Phase 6) |
| `hashInt`, `hashString`: 64-bit FNV-1a with the top bit cleared, the same everywhere [9] | `almrt::tests::the_hashes_are_the_published_fnv1a`, `tests/conformance/run-library` | tested |
| `assert(c)` raises `AssertFailed`, and the report shows the source text of `c` [9] | `tests/conformance/run-library` | partial (the report text is not pinned) |
| the bit operations never overflow and the wrap operations never raise [9.5] | `tests/conformance/run-library` | tested |
| `shl`/`shr` by 64 or more give 0, or 0 or -1 by the sign; the rotates take the count modulo 64 [9.5] | `tests/conformance/run-library` | tested |
| `shl`, `shr`, `rotl`, `rotr` raise `NegativeSize` on a negative count [9.5] | — | todo |
| `gcd` is non-negative, with `gcd(0, 0) = 0` [9.5] | `tests/conformance/run-library` | tested |
| `divide(a, b, k)` is the quotient rounded once to scale `k`, whatever the operands' scales [7.4], [9.5] | `tests/conformance/run-fixed` | tested |
| `rescale(x, k)` changes the scale, filling zeros when `k` is larger [7.4] | `tests/conformance/run-fixed` | tested |
| a call with a mode rounds as the mode says and never raises `LostPrecision` [7.4] | `tests/conformance/run-fixed` | tested |
| a rounding-mode byte means the same thing in the artifact, in the ABI and in the runtime (ir §3.3, abi §12.1) | `dec::tests::a_mode_byte_means_what_the_artifact_says_it_means` | tested |
| `floor`, `ceiling` and `truncate` round the three ways, and are not rounding steps [7.4], [9.5] | `dec::tests::whole_rounds_the_three_ways_the_table_names`, `tests/conformance/run-fixed` | tested |
| `units(x)` is the coefficient and `truncate(x)` is the value [9.5] | `dec::tests::units_is_the_coefficient_and_truncate_is_the_value`, `tests/conformance/run-fixed` | tested |
| `fromUnits(n, k)` places the point without computing, `i64::MIN` included [9.5] | `dec::tests::from_units_places_the_point_without_computing` | tested |
| `abs` of the smallest `int` raises `Overflow` [9.5] | `dec::tests::abs_of_the_smallest_int_overflows` | tested |
| `power(b, e)` on an `int`: `NegativeSize` on a negative `e`, `Overflow` as usual, `power(b, 0)` is 1 [9.5] | `dec::tests::int_power_is_checked_at_both_ends`, `tests/conformance/run-fixed` | tested |
| `power(b, e)` on a `fixed` is exact and unrolls into charged multiplies, so a large `e` is not one step [8.4], [9.5] | `tests/conformance/run-fixed` | partial (the charge is emitted; nothing reads the balance yet) |
| `min` and `max` on `fixed` take the larger scale of their operands [9.5] | `tests/conformance/run-fixed` | tested |
| `sign(x)` is -1, 0 or 1 on either kind of number [9.5] | `tests/conformance/run-fixed`, `dec::tests::the_int_comparisons_answer_as_the_table_says` | tested |
| `fixedStr(x)` writes all the scale digits (`-1.50`, `0.00`, `7`) [9.2] | `tests/conformance/run-fixed` | tested |
| `strFixed(s, k)` is a rounding step, and raises `FormatError` or `NilReference` [9.2], [7.4] | `dec::tests::parsing_more_digits_than_the_scale_is_a_rounding_step`, `tests/conformance/run-fixed` | tested |
| an `int` argument of a `fixed` built-in is scale 0, through one conversion and not a second procedure [7.4] | `tests/conformance/run-fixed` | tested |
| a compiler-emitted runtime helper is not a library name, so a program cannot call one (abi §12.1) | `library::tests::an_emitted_helper_is_not_callable_from_source`, `library::tests::the_emitted_helpers_match_the_document` | tested |
| a corpus case whose manifest will not load is reported, not dropped from the gate | `almbe run` (mutation-tested) | tested |
| `--depth` is enforced at `alm_enter`, raising `StackOverflow` [8.9] | `tests/conformance/run-stack-overflow` | tested |
| `--strict-steps` raises `OutOfSteps` at the next charge once the balance is spent [8.4] | `tests/conformance/run-strict-steps` | tested |
| "a run that raises no `OutOfSteps` gives the same results for every value of `--steps`" under `--strict-steps` [8.4] (D14) | `almbe::run::strict_steps_gives_the_same_answer_for_every_budget` (98 programs at 3 budgets, 194 comparisons) | tested |
| the tasks of a round run in an unspecified order and every ordering a program can see is fixed at the boundary, so the answer does not depend on the interleaving [8.3] | `almbe::run::every_program_gives_the_same_answer_under_a_perturbed_interleaving` (106 programs, 424 comparisons, under `ALM_JITTER`) | tested |
| step 1 writes buffered output "in task-number order", which is not the order the `spawn` calls reached the runtime in [8.3], [8.1] | `tests/conformance/run-output-order` (two creators spawning in one round), under the interleaving test | tested |
| the balance is set to `N` at the raise, so handlers and deferred calls can run [8.4] | `tests/conformance/run-out-of-steps-caught` (mutation-tested: the program never terminates) | tested |
| a refresh **adds** `N` and caps at `N`, so an overspent task idles for as many rounds as it owes [8.4] | `tests/conformance/run-strict-steps` | partial (the strict path; the parking path needs a second task) |
| a corpus program that does not terminate is a failure of the gate, named, not a hang | `almbe run::wait_or_kill` (mutation-tested) | tested |
| the archive the gate links against is the one just built, not whatever was there | `almbe run::runtime_archive` | tested |
| a `std` procedure in the runtime follows the ordinary convention (abi §12) | `almbe run::every_program_that_builds_gives_the_answer_its_manifest_states` | tested |
| the Alúma-written part of `std` is compiled by the same compiler as a user program, from `--std` [9.4] | `tests/conformance/std`, `tests/conformance/std-tests` | tested |
| `std` is loaded first, whether or not it has a source file: every module imports it [4.1], [4.2] | `load::tests::std_is_always_first` | tested |
| a `std.alm` on `--path` is **not** the standard library: `std` cannot be declared [4.1] | `load::tests::a_std_alm_on_the_module_path_is_not_the_standard_library` | tested |
| `concat`, `stringcmp`, `stringEqual`: a new string, lexicographic order of char codes, same length and characters [9] | `tests/conformance/std-tests` | tested |
| `substring(s, start, n)`: at most `n`, `IndexRange` outside 0 to `len(s)`, `NegativeSize` for a negative `n` [9.4] | `tests/conformance/std-tests` | tested |
| `find(s, t, from)`: the lowest index at or after `from`, or -1; an empty `t` is found at `from`; `IndexRange` on `from` [9.4] | `tests/conformance/std-tests` | tested |
| `startsWith`, `endsWith` [9.4] | `tests/conformance/std-tests` | tested |
| `join(parts, sep)` puts `sep` between the parts [9.4] | `tests/conformance/std-tests` | tested |
| `split(s, sep)`: at least one element, adjacent separators give empty pieces, an empty `sep` raises `FormatError` [9.4] | `tests/conformance/std-tests` | tested |
| `repeat(s, n)`: `n` copies, `NegativeSize` for a negative `n` [9.4] | `tests/conformance/std-tests` | tested |
| `padLeft`, `padRight`: to `width` with `c`, and a **copy** of `s` when it is already long enough [9.4] | `tests/conformance/std-tests` | tested |
| `trim(s)` removes space, tab, line feed and carriage return, and nothing else [9.4] | `tests/conformance/std-tests` | tested |
| a `tap` argument given to a polymorphic built-in is converted like any other, since no runtime procedure takes a tap (A-010, abi §5) | `tests/conformance/std-tests` (`len` on a `tap array of char`) | tested |
| a selection through a `tap array of T` is charged as a tap, not as a ref [8.4] (ir §3.8) | `tests/conformance/std`, `tests/conformance/std-tests` | tested |
| a test module is named after what it tests with `Test` at the end, checks with `assert`, returns 0 (style guide §14) | `tests/conformance/std-tests` | tested |

## Runtime [7.5], [8], [9] — Phase 4 onward

| Rule | Test | Status |
|---|---|---|
| each of the 22 predefined exceptions is raised where the table says | — | todo |
| the `uncaught` and `failed` report forms | — | todo |
| exit statuses 0, the `int` form, 1 for uncaught [9.1] | `tests/conformance/run-exit-status`, `tests/conformance/run-exit-overflow`, `tests/conformance/run-report` | tested |
| a returned status outside 0 to 255 is the `return` raising `Overflow`, not a truncation to the low byte [9.1] | `tests/conformance/run-exit-overflow` | tested |
| exit statuses 130 and 143, for the signals of [8.11] | `tests/conformance/run-signal-closes`, `tests/conformance/run-signal-twice`, `almrt::signal::the_two_statuses_are_the_ones_the_section_names` | tested |
| a signal is "applied at step 7 of the boundary at which it takes effect, as a `cancel` of the initial task"; the tree then closes by [8.11]'s ordinary procedure | `tests/conformance/run-signal-closes` | tested |
| a `Closed` that leaves the *initial* task's body "counts as a normal end, and is not a failure" [8.11 step 6]: no report, and not status 1 | `tests/conformance/run-signal-closes` (the empty `[stderr]`) | tested |
| "A second signal ends the program at once with the same status, without running any deferred call" [8.11] | `tests/conformance/run-signal-twice` (`INT` then `TERM`, status 130) | tested |
| the backstop applies to the initial task, where the stop is the process exit [8.11], [5.1] | `tests/conformance/run-signal-backstop` | tested |
| a signal is "recorded with its round" for replay [8.11], [8.7] | — | todo |
| a signal arriving while a task is blocked in a read is applied at that boundary [8.3 step 9] | — | todo |
| `now()` is "sampled once at the start of each round, so every task sees the same value in a round" [9.6] | `tests/conformance/run-time-clock` | tested |
| `sleep(ms)` "blocks the task until the first round that starts at or after `now() + ms`"; `sleep(0)` is `sync()`; a negative `ms` raises `NegativeSize` [9.6] | `tests/conformance/run-time-clock`, `tests/conformance/run-time-errors` | tested |
| `round()` answers a `Round`, "the first round is 1", and 0 in a `share` initializer [9.6] | `tests/conformance/run-time-rounds`, `tests/conformance/run-time-initializer` | tested |
| `sleepRounds(n)` lands on `round() + n`; `sleepRounds(0)` is `sync()`; a negative `n` raises `NegativeSize`; `BadContext` in an initializer [9.6] | `tests/conformance/run-time-rounds`, `tests/conformance/run-time-errors`, `tests/conformance/run-time-initializer` | tested |
| "A round does not wait for time to pass unless every task is blocked and a sleeper is the next thing due"; a task in `sleepRounds` does not wait for time [9.6] | `tests/conformance/run-time-clock` (the wait), `tests/conformance/run-time-rounds` (the rounds go on at once) | partial |
| `random(n)` answers `0 <= r < n`; "`n` less than 1 raises `NegativeSize`", checked before any draw (ADR-012) | `tests/conformance/run-random-stream`, `almrt::time::a_refused_bound_does_not_move_the_stream` (the order, which no program can see) | tested |
| "Each task has its own random sequence, determined by the run seed (8.9) and the task number" [9.6] | `tests/conformance/run-random-stream`, `almrt::time::each_task_number_has_a_stream_of_its_own` | tested |
| the generator is SplitMix64 with rejection sampling, as ADR-012 pins it | `almrt::time::the_generator_is_the_one_the_adr_writes_down`, `almrt::time::the_rejection_bound_is_the_remainder_of_the_word`, `almrt::time::a_draw_is_inside_the_bound_and_every_value_comes_up` | tested |
| "The clock value of each round and the seed are outside events and are recorded for replay (8.7)" | — | todo |
