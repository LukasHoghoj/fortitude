; The formatting rules of the formatter, see DESIGN.md. They only say what is
; a style choice: without a rule, two tokens have a blank between them only if
; they would be read differently without it.

; --- Spacing ---

["," ";"] @nospace.before @space.after
"(" @nospace.after
")" @nospace.before

["::" "=" "=>" "==" "/=" "<" "<=" ">" ">="] @space.before @space.after

; Binary operators, but not unary ones as in 'a = -1'
(math_expression operator: ["+" "-" "*" "/"] @space.before @space.after)
(binary_expression operator: ["+" "-"] @space.before @space.after)
(logical_expression left: (_) operator: _ @space.before @space.after)
(logical_expression operator: _ @space.after argument: (_))
(user_defined_operator) @space.after
(_ left: (_) operator: (user_defined_operator) @space.before)
(relational_expression operator: _ @space.before @space.after)

(assignment "=" @nospace.before @nospace.after)

; Keywords followed by a bracket or an operator
(if_statement "if" @space.after)
(arithmetic_if_statement "if" @space.after)
(elseif_clause ["if" "elseif"] @space.after)
(elsewhere_clause ["where" "elsewhere"] @space.after)
(where_statement "where" @space.after)
(forall_statement "forall" @space.after)
(while_statement "while" @space.after)
(associate_statement "associate" @space.after)
(select_case_statement ["case" "selectcase"] @space.after)
(select_type_statement ["type" "selecttype"] @space.after)
(select_rank_statement ["rank" "selectrank"] @space.after)
(case_statement "case" @space.after)
(type_statement ["is" "typeis" "classis"] @space.after)
(rank_statement "rank" @space.after)
(print_statement "print" @space.after)
(read_statement "read" @space.after . (format_identifier))
(file_position_statement . _ @space.after)
(keyword_statement "to" @space.after)
(coarray_statement . _ @space.after . _)
(coarray_team_statement "team" @space.after)
(included_items ":" @space.after)
(parameter_statement "parameter" @space.after)

; 'common /blk/ a, b' and 'data a, b /1, 2/'
(common_statement "common" @space.after)
(namelist_statement "namelist" @space.after)
(variable_group (name) . "/" @space.after)
(common_statement (variable_group) @space.before)
(data_value) @space.before

; What follows a closing bracket
(if_statement (parenthesized_expression) @space.after)
(arithmetic_if_statement (parenthesized_expression) @space.after)
(elseif_clause (parenthesized_expression) @space.after)
(elsewhere_clause (parenthesized_expression) @space.after)
(where_statement (parenthesized_expression) @space.after)
(forall_statement ")" @space.after)
(submodule_statement ")" @space.after)
(keyword_statement ")" @space.after)
(write_statement ")" @space.after)
(read_statement ")" @space.after)
[
 (intrinsic_type)
 (derived_type)
 (procedure)
 (type_qualifier)
 (block_label_start_expression)
] @space.after
[
 (function_result)
 (language_binding)
 (block_label)
] @space.before

; --- Line breaks (see also wrap.scm) ---

; An include line can't be continued
(include_statement) @single-line

; --- Indentation ---

[
 (module)
 (submodule)
 (subroutine)
 (function)
 (module_procedure)
 (interface)
 (block_data)
 (derived_type_definition)
 (enum)
 (enumeration_type)
 (block_construct)
 (associate_statement)
 (if_statement)
 (where_statement)
 (forall_statement)
 (select_case_statement)
 (select_type_statement)
 (select_rank_statement)
 (coarray_team_statement)
 (coarray_critical_statement)
] @indent.begin
; A main program doesn't need a 'program' statement
(program (program_statement)) @indent.begin
; Not 'do 10 i = 1, n', which may share its end with other loops
(do_loop (do_statement !do_label)) @indent.begin

[
 (contains_statement)
 (elseif_clause)
 (else_clause)
 (elsewhere_clause)
 (case_statement)
 (type_statement)
 (rank_statement)
] @indent.branch

[
 (end_program_statement)
 (end_module_statement)
 (end_submodule_statement)
 (end_subroutine_statement)
 (end_function_statement)
 (end_module_procedure_statement)
 (end_interface_statement)
 (end_block_data_statement)
 (end_type_statement)
 (end_enum_statement)
 (end_enumeration_type_statement)
 (end_block_construct_statement)
 (end_associate_statement)
 (end_if_statement)
 (end_do_loop_statement)
 (end_where_statement)
 (end_forall_statement)
 (end_select_statement)
 (end_coarray_team_statement)
 (end_coarray_critical_statement)
] @indent.end
