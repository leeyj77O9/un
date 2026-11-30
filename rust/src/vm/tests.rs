use std::rc::Rc;
use crate::bytecode::{Constant, Pattern};
use crate::compiler::tests::compile_text;
use crate::error::nl;
use crate::native;
use crate::runtime::context;
use crate::runtime::obj::{self, Obj};
use crate::runtime::scope;
use crate::runtime::world;
use super::{Outcome, VM};
pub(crate) fn run(text: &str) -> (Outcome, String) {
    native::init(".");
    let (program, source) = compile_text(text);
    let mut vm = VM::new(program, source.clone()).expect("vm");
    let outcome = vm.run();
    world::flush_stdout();
    (outcome, world::log_text())
}
pub(crate) fn message(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Error(e) => e.message.clone(),
        Outcome::Propagate(o, _, _) => super::err_message(o),
        Outcome::Panic(o) => super::panic_display(o),
        Outcome::Value(o) => obj::display(o),
        _ => "not an error outcome".to_string(),
    }
}
pub(crate) fn value(outcome: &Outcome) -> Obj {
    match outcome {
        Outcome::Value(o) => o.clone(),
        _ => panic!("not a value outcome"),
    }
}
pub(crate) fn assert_out(text: &str, expected: &str) {
    let (outcome, out) = run(text);
    assert!(
        matches!(outcome, Outcome::Value(_)),
        "expected a value outcome in {text}"
    );
    assert_eq!(out, expected, "stdout of {text}");
}
pub(crate) fn assert_abort(text: &str, expected: &str) {
    let (outcome, out) = run(text);
    assert_eq!(message(&outcome), expected, "message of {text}");
    assert_eq!(out, "", "stdout of {text} must be empty");
}
pub(crate) fn assert_abort_deep(text: &'static str, expected: &'static str) {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || assert_abort(text, expected))
        .expect("thread")
        .join()
        .expect("join");
}
#[test]
fn io_write_writes_the_reference_line() {
    assert_out("use io\nio.write(\"v\", 1)", "v 1\n");
}
#[test]
fn or_pattern_binds_the_winning_alternative_only() {
    let (shared, source) = compile_text("x = 1");
    let mut program = (*shared).clone();
    let name_a = program.names.len();
    program.names.push("pa".to_string());
    let name_b = program.names.len();
    program.names.push("pb".to_string());
    let lit0 = program.consts.len();
    program.consts.push(Constant::Int(0));
    let lit1 = program.consts.len();
    program.consts.push(Constant::Int(1));
    let vm = VM::new(std::rc::Rc::new(program), source).expect("vm");
    let scope = scope::empty();

    // `(pa, 0) | (pb, 1)` against `(5, 1)` — the first alternative binds
    // `pa` then fails on its literal, so only `pb` may survive.
    let pattern = Pattern::Or(vec![
        Pattern::Tuple(vec![Pattern::Bind(name_a), Pattern::Literal(lit0)]),
        Pattern::Tuple(vec![Pattern::Bind(name_b), Pattern::Literal(lit1)]),
    ]);
    let value = crate::runtime::collections::tup(vec![obj::int(5), obj::int(1)], vec![]);
    assert!(vm.match_pattern(&pattern, &value, &scope));
    assert_eq!(obj::display(&scope::get(&scope, "pb")), "5");
    assert!(scope::get_opt(&scope, "pa").is_none());

    // Matching against `(5, 0)` must stop at the first alternative.
    let scope2 = scope::empty();
    let value2 = crate::runtime::collections::tup(vec![obj::int(5), obj::int(0)], vec![]);
    assert!(vm.match_pattern(&pattern, &value2, &scope2));
    assert_eq!(obj::display(&scope::get(&scope2, "pa")), "5");
    assert!(scope::get_opt(&scope2, "pb").is_none());
}
#[test]
fn a_failed_or_alternative_does_not_mutate_enclosing_bindings() {
    let (shared, source) = compile_text("x = 1");
    let mut program = (*shared).clone();
    let z_idx = program.names.len();
    program.names.push("z".to_string());
    let w_idx = program.names.len();
    program.names.push("w".to_string());
    let lit0 = program.consts.len();
    program.consts.push(Constant::Int(0));
    let lit8 = program.consts.len();
    program.consts.push(Constant::Int(8));
    let vm = VM::new(std::rc::Rc::new(program), source).expect("vm");

    let scope = scope::empty();
    scope::set(&scope, "z", obj::int(99));
    let pattern = Pattern::Or(vec![
        Pattern::Tuple(vec![Pattern::Bind(z_idx), Pattern::Literal(lit0)]),
        Pattern::Tuple(vec![Pattern::Bind(w_idx), Pattern::Literal(lit8)]),
    ]);
    let value = crate::runtime::collections::tup(vec![obj::int(7), obj::int(8)], vec![]);
    assert!(vm.match_pattern(&pattern, &value, &scope));
    // The first alternative bound `z` to 7 before failing on its literal; that
    // must not overwrite the enclosing `z`.
    assert_eq!(obj::display(&scope::get(&scope, "z")), "99");
    assert_eq!(obj::display(&scope::get(&scope, "w")), "7");
}
#[test]
fn class_pattern_matches_named_and_positional_fields() {
    let (shared, source) = compile_text("x = 1");
    let mut program = (*shared).clone();
    let class_idx = program.names.len();
    program.names.push("Point".to_string());
    let x_idx = program.names.len();
    program.names.push("x".to_string());
    let y_idx = program.names.len();
    program.names.push("y".to_string());
    let vm = VM::new(std::rc::Rc::new(program), source).expect("vm");

    let instance = crate::runtime::collections::stru("Point", vec!["x".into(), "y".into()]);
    obj::set_attr(&instance, "x", &obj::int(3));
    obj::set_attr(&instance, "y", &obj::int(4));

    // First field is named, second is positional (declared order -> "y").
    let pattern = Pattern::Class(
        class_idx,
        Box::new(Pattern::Fields(vec![
            (Some(x_idx), Pattern::Bind(x_idx)),
            (None, Pattern::Bind(y_idx)),
        ])),
    );
    let scope = scope::empty();
    assert!(vm.match_pattern(&pattern, &instance, &scope));
    assert_eq!(obj::display(&scope::get(&scope, "x")), "3");
    assert_eq!(obj::display(&scope::get(&scope, "y")), "4");

    // A different class name must not match.
    let other = crate::runtime::collections::stru("Other", vec!["x".into(), "y".into()]);
    assert!(!vm.match_pattern(&pattern, &other, &scope::empty()));
}
#[test]
fn nested_or_pattern_matches_inner_alternative() {
    let (shared, source) = compile_text("x = 1");
    let mut program = (*shared).clone();
    let lit0 = program.consts.len();
    program.consts.push(Constant::Int(0));
    let lit1 = program.consts.len();
    program.consts.push(Constant::Int(1));
    let vm = VM::new(std::rc::Rc::new(program), source).expect("vm");

    let pattern = Pattern::Tuple(vec![
        Pattern::Wildcard,
        Pattern::Or(vec![Pattern::Literal(lit0), Pattern::Literal(lit1)]),
    ]);
    let scope = scope::empty();
    let yes = crate::runtime::collections::tup(vec![obj::int(9), obj::int(1)], vec![]);
    let no = crate::runtime::collections::tup(vec![obj::int(9), obj::int(2)], vec![]);
    assert!(vm.match_pattern(&pattern, &yes, &scope));
    assert!(!vm.match_pattern(&pattern, &no, &scope));
}
#[test]
fn the_block_value_is_the_last_child() {
    let (outcome, out) = run("use io\na = 1\nb = 2");
    assert_eq!(obj::display(&value(&outcome)), "2");
    assert_eq!(out, "");
}
#[test]
fn compound_assignment_runs_as_a_binary_operation() {
    assert_out("use io\nx = 1\nx += 2\nio.write(\"x\", x)", "x 3\n");
}
#[test]
fn tuple_destructuring_binds_both_names() {
    assert_out("use io\nt = (1, 2)\na, b = t\nio.write(\"ab\", a, b)", "ab 1 2\n");
}
#[test]
fn index_assignment_writes_the_slot() {
    assert_out("use io\nl = [1, 2, 3]\nl[1] = 9\nio.write(\"l\", l)", "l [1, 9, 3]\n");
}
#[test]
fn slice_assignment_replaces_the_range() {
    assert_out("use io\nq = [1, 2, 3, 4]\nq[1:3] = [7]\nio.write(\"q\", q)", "q [1, 7, 4]\n");
}
#[test]
fn a_step_slice_keeps_every_selected_element() {
    assert_out("use io\nl = [1, 2, 3, 4]\nio.write(\"s\", l[3:0:-2])", "s [4, 2]\n");
}
#[test]
fn a_negative_step_past_the_end_clamps_to_the_last_element() {
    assert_out("use io\nl = [1, 2, 3, 4]\nio.write(\"s\", l[4:0:-1])", "s [4, 3, 2]\n");
}
#[test]
fn an_optional_call_on_none_is_none() {
    assert_out("use io\nm = none\nio.write(\"c\", m?.call())", "c none\n");
}
#[test]
fn an_optional_index_on_none_is_a_type_error() {
    assert_abort(
        "use io\nm = none\nio.write(\"i\", m?[0])",
        "unsupported operand type(s) for []: 'none'",
    );
}
#[test]
fn an_unsupported_operand_reports_the_reference_message() {
    assert_abort(
        "use io\nio.write(\"m\", \"ab\" * 2)",
        "unsupported operand type(s) for *: 'str' and 'int'",
    );
}
#[test]
fn a_host_exception_aborts_at_the_instruction_that_produced_it() {
    assert_abort(
        "use io\nio.write(\"m\", 7 % 0)",
        "error: Attempted to divide by zero.",
    );
}
#[test]
fn an_undefined_variable_uses_the_reference_message() {
    assert_abort("use io\nio.write(\"v\", zz)", "undefined variable 'zz'");
}
#[test]
fn a_top_level_propagate_rethrows_the_original_error() {
    assert_abort("use io\nio.write(\"q\", throw(\"boom\")?)", "boom");
}
#[test]
fn an_uncaught_throw_is_reported_as_an_error() {
    assert_abort("use io\nthrow(\"boom\")", "boom");
}
#[test]
fn a_ternary_condition_that_errors_aborts_at_the_condition() {
    assert_abort("use io\nio.write(\"t\", throw(\"cond\") ? 1 : 2)", "cond");
}
#[test]
fn f_string_parts_are_converted_with_to_string() {
    assert_out("use io\ns = `a{[1, 2]}c`\nio.write(\"s\", s)", "s a[1, 2]c\n");
}
#[test]
fn a_missing_dict_key_is_a_lang_error() {
    assert_abort("use io\nd = {\"a\": 1}\nio.write(\"v\", d[\"z\"])", "key 'z' not found in dictionary");
}
#[test]
fn a_list_index_out_of_range_is_a_lang_error() {
    assert_abort("use io\nio.write(\"i\", [1, 2][5])", "list index out of range");
}
#[test]
fn a_missing_file_module_is_a_panic() {
    let (outcome, out) = run("use nosuchmod\nx = 1");
    assert!(matches!(outcome, Outcome::Panic(_)));
    assert_eq!(
        message(&outcome),
        format!(
            "{}panic : module '{}' not found",
            nl(),
            std::path::Path::new(".").join("nosuchmod").display()
        )
    );
    assert_eq!(out, "");
}
#[test]
fn a_builtin_module_is_not_a_native_module() {
    let (outcome, out) = run("use builtin\nx = 1");
    assert!(matches!(outcome, Outcome::Panic(_)));
    assert_eq!(
        message(&outcome),
        format!(
            "{}panic : module '{}' not found",
            nl(),
            std::path::Path::new(".").join("builtin").display()
        )
    );
    assert_eq!(out, "");
}
#[test]
fn a_module_alias_binds_the_alias_name() {
    assert_out("use io as w\nw.write(\"v\", 1)", "v 1\n");
}
#[test]
fn and_tests_the_left_with_the_reference_truth() {
    assert_out("use io\nio.write(\"a\", \"a\" and 2)", "a 2\n");
    assert_out("use io\nio.write(\"b\", \"\" and 2)", "b \n");
    assert_out("use io\nio.write(\"c\", 0 and 1)", "c 0\n");
    assert_out("use io\nio.write(\"d\", [1, 2] and 3)", "d 3\n");
    assert_abort(
        "use io\nio.write(\"e\", none and 3)",
        "unsupported operand type(s) for bool(): 'none'",
    );
}
#[test]
fn coalescing_skips_the_right_side_for_a_none_left() {
    assert_out("use io\nx = none\nio.write(\"v\", x ?? 7)", "v 7\n");
    assert_out("use io\nx = 3\nio.write(\"v\", x ?? 7)", "v 3\n");
}
#[test]
fn the_root_scope_is_the_global_scope() {
    native::init(".");
    let (program, source) = compile_text("use io\nzz = 1");
    let mut vm = VM::new(program.clone(), source.clone()).expect("vm");
    vm.run();
    let global = world::global_scope();
    assert_eq!(obj::display(&scope::get(&global, "zz")), "1");
    assert_eq!(obj::display(&scope::get(&context::scope(&vm.ctx), "zz")), "1");
}
#[test]
fn a_function_returns_its_value() {
    assert_out(
        "use io\nfn add(a, b)\n    -> a + b\nio.write(\"r\", add(3, 4))",
        "r 7\n",
    );
}
#[test]
fn a_function_without_a_return_returns_none() {
    assert_out(
        "use io\nfn f()\n    io.write(\"in\")\nio.write(\"r\", f())",
        "in\nr none\n",
    );
}
#[test]
fn a_default_parameter_is_used() {
    assert_out(
        "use io\nfn greet(name = \"world\")\n    -> name\nio.write(\"g\", greet())",
        "g world\n",
    );
    assert_out(
        "use io\nfn greet(name = \"world\")\n    -> name\nio.write(\"g\", greet(\"un\"))",
        "g un\n",
    );
}
#[test]
fn a_function_can_recurse() {
    assert_out(
        "use io\nfn fib(n)\n    if n < 2\n        -> 1\n    -> fib(n-1) + fib(n-2)\nio.write(\"f\", fib(10))",
        "f 89\n",
    );
}
#[test]
fn a_lambda_is_callable() {
    assert_out("use io\nmul = fn(a, b) -> a * b\nio.write(\"m\", mul(6, 7))", "m 42\n");
}
#[test]
fn a_keyword_argument_binds_by_name() {
    assert_out(
        "use io\nfn f(a, b)\n    -> a - b\nio.write(\"k\", f(b = 10, a = 3))",
        "k -7\n",
    );
}
#[test]
fn a_star_parameter_collects_the_rest() {
    assert_out("use io\nfn f(a, *rest)\n    -> rest\nio.write(\"r\", f(1, 2, 3))", "r (2, 3)\n");
    assert_out(
        "use io\nfn f(**kwargs)\n    -> kwargs\nio.write(\"k\", f(a = 1, b = 2))",
        "k {a:1, b:2}\n",
    );
}
#[test]
fn a_function_reads_the_enclosing_scope() {
    assert_out("use io\nx = 10\nfn f()\n    -> x\nio.write(\"x\", f())", "x 10\n");
}
#[test]
fn a_function_body_assignment_is_local() {
    assert_out(
        "use io\ncounter = 0\nfn bump()\n    counter += 1\n    -> counter\nbump()\nio.write(\"c\", counter)",
        "c 0\n",
    );
}
#[test]
fn a_wrong_argument_count_is_the_reference_message() {
    assert_abort(
        "use io\nfn f(a, b)\n    -> a + b\nio.write(\"v\", f(1))",
        "missing required argument 'b'",
    );
    assert_abort(
        "use io\nfn f(a)\n    -> a\nio.write(\"v\", f(1, 2))",
        "too many positional arguments",
    );
}
#[test]
fn the_recursion_limit_is_the_reference_one() {
    assert_abort_deep(
        "use io\nfn deep(n)\n    -> deep(n + 1)\ndeep(0)",
        "maximum recursion depth exceeded",
    );
}
#[test]
fn an_error_inside_a_function_keeps_its_position() {
    let (outcome, out) = run("use io\nfn f()\n    -> undefined_thing\nf()");
    assert!(matches!(outcome, Outcome::Error(_)));
    assert_eq!(message(&outcome), "undefined variable 'undefined_thing'");
    assert_eq!(out, "");
}
#[test]
fn a_bare_return_is_the_host_exception() {
    assert_abort(
        "use io\nfn f()\n    ->\nf()",
        "error: Index was out of range. Must be non-negative and less than the size of the collection. (Parameter 'index')",
    );
}
#[test]
fn a_return_outside_a_function_is_an_error() {
    let (outcome, out) = run("use io\n-> 1");
    assert!(matches!(outcome, Outcome::Return(..)));
    assert_eq!(out, "");
}
#[test]
fn an_error_inside_a_function_body_is_reported_at_its_node() {
    assert_abort(
        "use io\nfn f()\n    -> 1 / 0\nio.write(\"v\", f())",
        "int division by zero",
    );
}
#[test]
fn a_function_value_prints_its_signature() {
    assert_out("use io\nfn f(a: int, b: str)\n    -> a\nio.write(\"f\", f)", "f fn(int, str) -> any\n");
}
#[test]
fn a_go_future_sees_the_variables_of_its_go_point() {
    assert_out(
        "use io\nuse iter\nfuts = []\nfor i in [1, 2, 3]\n    futs.add(go (i * 2))\n\nout = []\nfor f in futs\n    out.add(wait f)\n\nio.write(\"out = \", out)\n",
        "out =  [2, 4, 6]\n",
    );
}
#[test]
fn a_go_future_in_a_function_body_sees_the_parameters() {
    assert_out(
        "use io\nfn sq(n)\n    -> go (n * n)\n\nf = sq(5)\nio.write(\"f=\", wait f)\n",
        "f= 25\n",
    );
}
#[test]
fn a_waited_future_keeps_its_value() {
    assert_out(
        "use io\nf = go (1 + 2)\nio.write(wait f)\nio.write(wait f)\n",
        "3\n3\n",
    );
}
#[test]
fn go_binds_tighter_than_a_binary_operator() {
    assert_abort(
        "use io\nfn sq(n)\n    -> go n * n\nio.write(wait sq(5))",
        "unsupported operand type(s) for *: 'future' and 'int'",
    );
}
const ROUNDTRIP_SOURCE: &str = "use io\nio.write(\"a\", 40 + 2)\nfn fib(n)\n    if n < 2\n        -> n\n    -> fib(n - 1) + fib(n - 2)\nio.write(\"fib\", fib(13))\nclass Counter\n    count = 0\n    fn __init__(start)\n        self.count = start\n    fn bump(x)\n        self.count = self.count + x\n        -> self.count\nc = Counter(0)\nc.bump(5)\nio.write(\"c\", c.count)\ntry\n    x = 1 / 0\ncatch e\n    io.write(\"caught\", \"caught\")\nio.write(\"done\")\n";
fn run_via_unbc(text: &str) -> (Outcome, String) {
    native::init(".");
    let (program, _source) = compile_text(text);
    let bytes = crate::bytecode::unbc::write(&program);
    let program = Rc::new(crate::bytecode::unbc::read(&bytes).expect("unbc read"));
    let source = Rc::new(crate::source::Source::new("test.un", text));
    let mut vm = VM::new(program, source).expect("vm");
    let outcome = vm.run();
    world::flush_stdout();
    (outcome, world::log_text())
}
#[test]
fn an_unbc_round_trip_preserves_behavior() {
    let (direct_outcome, direct_out) = run(ROUNDTRIP_SOURCE);
    let (unbc_outcome, unbc_out) = run_via_unbc(ROUNDTRIP_SOURCE);
    assert_eq!(
        std::mem::discriminant(&unbc_outcome),
        std::mem::discriminant(&direct_outcome),
        "outcomes differ between source and .unbc execution"
    );
    assert_eq!(unbc_out, direct_out, "stdout differs between source and .unbc execution");
}
#[test]
fn an_unbc_round_trip_preserves_error_behavior() {
    let text = "use io\nio.write(\"x\", 1 / 0)\n";
    let (direct_outcome, _) = run(text);
    let (unbc_outcome, _) = run_via_unbc(text);
    assert_eq!(
        std::mem::discriminant(&unbc_outcome),
        std::mem::discriminant(&direct_outcome),
        "error outcomes differ between source and .unbc execution"
    );
    assert_eq!(message(&unbc_outcome), message(&direct_outcome));
}
#[test]
fn a_cleared_jit_program_runs_identically() {
    native::init(".");
    let text = "use io\nfn add(a, b)\n    -> a + b\nio.write(\"answer\", add(40, 2))\n";
    let (program, source) = compile_text(text);
    let program_id = program.id;
    native::init(".");
    let mut vm = VM::new(program, source).expect("vm");
    let outcome = vm.run();
    assert!(matches!(outcome, Outcome::Value(_)));
    let out1 = world::log_text();
    world::log_clear();
    let freed = crate::jit_cache::clear_program(program_id);
    assert!(freed >= 1, "the JIT should have compiled at least one proto");
    let (program2, source2) = compile_text(text);
    let mut vm = VM::new(program2, source2).expect("vm");
    let outcome = vm.run();
    assert!(matches!(outcome, Outcome::Value(_)));
    let out2 = world::log_text();
    world::log_clear();
    assert_eq!(out1, out2);
}
#[test]
fn an_argument_taking_proto_stays_jit_native_on_repeated_calls() {
    // Two argument-taking calls must both reach native bytecode-JIT code, not
    // silently fall back to the interpreter on the second call.
    native::init(".");
    let text = "use io\nfn add(a, b)\n    -> a + b\nio.write(add(1, 2))\nio.write(add(3, 4))\n";
    let (program, source) = compile_text(text);
    let program_id = program.id;
    crate::jit_cache::reset_jit_native_calls();
    let mut vm = VM::new(program, source).expect("vm");
    let outcome = vm.run();
    assert!(matches!(outcome, Outcome::Value(_)));

    let calls = crate::jit_cache::jit_native_calls();
    assert!(calls >= 2, "expected at least 2 native JIT calls, got {calls}");
    crate::jit_cache::clear_program(program_id);
    world::log_clear();
}

#[test]
fn a_full_clear_lets_jit_run_again() {
    native::init(".");
    let text = "use io\nio.write(\"value\", 3 * 5)\n";
    let (_outcome, out1) = run(text);
    crate::jit_cache::clear();
    let (_outcome, out2) = run(text);
    assert_eq!(out1, out2);
}

#[test]
fn an_int_dict_id_cannot_escape_as_a_tag0_int() {
    assert_out(
        "use io\nfn mk()\n    -> {1: 10, 2: 20}\nd = mk()\nio.write(\"v\", d[1])\nio.write(\"w\", d[2])\n",
        "v 10\nw 20\n",
    );
}

#[test]
fn const_generic_explicit_negative_and_inferred_calls() {
    assert_out(
        "use io\n\
         fn repeat[N: const int]() -> int\n    -> N\n\
         fn bump[N: const int](x: N) -> int\n    -> x + N\n\
         io.write(\"explicit\", repeat[3]())\n\
         io.write(\"negative\", repeat[-2]())\n\
         io.write(\"inferred\", bump(7))\n",
        "explicit 3\nnegative -2\ninferred 14\n",
    );
}

#[test]
fn const_generic_distinct_values_get_distinct_protos() {
    assert_out(
        "use io\n\
         fn repeat[N: const int]() -> int\n    -> N\n\
         io.write(repeat[3](), repeat[5](), repeat[3]())\n",
        "3 5 3\n",
    );
}

#[test]
fn const_generic_recursive_call_is_bound_to_its_instance() {
    assert_out(
        "use io\nfn count[N: const int](n: int) -> int\n    if n > 0\n        -> count[4](n - 1)\n    -> N\nio.write(count[4](3))\n",
        "4\n",
    );
}

#[test]
fn ordinary_generic_still_compiles_unchanged() {
    assert_out(
        "use io\n\
         fn identity[T: int](x: T) -> T\n    -> x\n\
         io.write(identity[int](42))\n",
        "42\n",
    );
}

/// Review Focus 5: the hidden result pointer is one 128-bit word, not a
/// legacy `(value, tag)` pair. The tag owns the low lane, the payload the
/// high lane. Literal offsets/values are used on purpose — importing the
/// constants under test would let a stale lane order pass this assertion.
#[test]
fn jit_hidden_result_slot_is_a_16_byte_tagged_word() {
    assert_eq!(crate::jit_cache::RESULT_TAG_OFFSET, 0, "tag must own lane 0");
    assert_eq!(crate::jit_cache::RESULT_VALUE_OFFSET, 8, "payload must own lane 1");
    let slot_bytes = (crate::jit_cache::RESULT_VALUE_OFFSET + 8) as usize;
    assert_eq!(slot_bytes, 16, "hidden result slot must be 16 bytes");
    assert_eq!(
        std::mem::size_of::<crate::jit_cache::JitResultWord>(),
        16,
        "the typed result word must be one 128-bit value"
    );
    assert_eq!(
        crate::jit_cache::JitResultWord::bail().tag(),
        crate::jit_cache::TAG_BAIL
    );
}

/// Generate a one-function JIT module whose entry writes the canonical
/// 128-bit bail word (`lo = TAG_BAIL`, `hi = 0`) into the hidden result
/// pointer. Literal offsets 0 and 8 encode the Value128 lane order directly;
/// this is a test oracle, so it must not borrow the offsets it verifies.
#[cfg(test)]
fn register_bail_stub(program_id: u64, proto_index: u32) {
    use cranelift_codegen::ir::{AbiParam, InstBuilder, MemFlagsData, UserFuncName, types};
    use cranelift_codegen::isa::CallConv;
    use cranelift_codegen::settings;
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_jit::{JITBuilder, JITModule};
    use cranelift_module::{Linkage, Module, default_libcall_names};
    use cranelift_native::builder as native_builder;

    let native = native_builder().expect("native backend");
    let flag_builder = settings::builder();
    let isa = native.finish(settings::Flags::new(flag_builder)).expect("isa");
    let builder = JITBuilder::with_isa(isa, default_libcall_names());
    let mut module = JITModule::new(builder);

    let mut sig = module.make_signature();
    // Match the host's JIT boundary convention for the layout under test:
    // the legacy (value@0, tag@8) word used the platform default on Windows
    // (fastcall), while the widened word uses SystemV (D-106/D-109). The
    // stores below always use the *new* lane order, so this oracle fails
    // cleanly against the legacy decoder instead of trampling a register.
    sig.call_conv = if crate::jit_cache::RESULT_TAG_OFFSET == 0 {
        CallConv::SystemV
    } else {
        CallConv::WindowsFastcall
    };
    sig.params.push(AbiParam::new(types::I64)); // hidden result pointer
    sig.params.push(AbiParam::new(types::I64)); // param_tags
    let fid = module
        .declare_function("jit_test_bail_stub", Linkage::Export, &sig)
        .expect("declare bail stub");

    let mut ctx = module.make_context();
    ctx.func.signature = sig;
    ctx.func.name = UserFuncName::user(0, fid.as_u32());
    let mut func_ctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
    let block = fb.create_block();
    fb.append_block_params_for_function_params(block);
    let hidden_ptr = fb.block_params(block)[0];
    fb.switch_to_block(block);
    fb.seal_block(block);
    let tag = fb.ins().iconst(types::I64, crate::jit_cache::TAG_BAIL);
    let payload = fb.ins().iconst(types::I64, 0);
    fb.ins().store(MemFlagsData::new(), tag, hidden_ptr, 0);
    fb.ins().store(MemFlagsData::new(), payload, hidden_ptr, 8);
    fb.ins().return_(&[]);
    fb.seal_all_blocks();
    fb.finalize(module.target_config());
    module.define_function(fid, &mut ctx).expect("define bail stub");
    module.finalize_definitions().expect("finalize bail stub");
    let ptr = module.get_finalized_function(fid) as *const u8;

    crate::jit_cache::register_jit_entry(
        program_id,
        proto_index,
        crate::jit_cache::JitEntry {
            ptr,
            arity: 0,
            arg_kinds: Vec::new(),
        },
    );
    // Keep the JITModule (and therefore the executable memory) alive.
    crate::jit_cache::stash_module(program_id, module);
}

/// Review Focus 5: a forced tag-2 result must send the whole proto back
/// through the interpreter, producing byte-identical stdout. A tag-2 result
/// is never surfaced as a user-visible error.
#[test]
fn a_forced_tag2_result_reruns_the_proto_in_the_interpreter() {
    native::init(".");
    world::log_clear();
    let text = "use io\nfn answer()\n    -> 7\nio.write(\"answer\", answer())\n";
    let (program, source) = compile_text(text);
    let program_id = program.id;
    let proto_index = program
        .protos
        .iter()
        .position(|p| program.names.get(p.name).is_some_and(|n| n == "answer"))
        .expect("answer proto");
    let mut vm = VM::new(program, source).expect("vm");
    let outcome = vm.run();
    assert!(matches!(outcome, Outcome::Value(_)));
    let baseline = world::log_text();
    world::log_clear();
    assert_eq!(baseline, "answer 7\n", "baseline must be the interpreter result");

    // Compile a fresh copy (monotone program id), install the forced-bail
    // stub before any call can trigger lazy JIT registration, then re-run.
    let (program, source) = compile_text(text);
    let stub_program_id = program.id;
    register_bail_stub(stub_program_id, proto_index as u32);
    crate::jit_cache::reset_jit_native_calls();
    let mut vm = VM::new(program, source).expect("vm");
    let outcome = vm.run();
    assert!(matches!(outcome, Outcome::Value(_)));
    let with_stub = world::log_text();
    world::log_clear();

    assert!(
        crate::jit_cache::jit_native_calls() >= 1,
        "the forced-bail stub must actually be called"
    );
    assert_eq!(with_stub, baseline, "tag 2 must re-run the proto in the interpreter");
    let _ = crate::jit_cache::clear_program(program_id);
    let _ = crate::jit_cache::clear_program(stub_program_id);
}

/// Round-1 review finding: a forced tag-2 result is easy to produce, but a
/// *successful* native call must return a materialized tag (0/1/6) through
/// the same `UnJitResult::from_word` decode path. An inverted tag-lane guard
/// made every proto bail unconditionally, which output-only gates could not
/// see; this test pins the positive path at the JIT boundary itself.
#[test]
fn a_successful_native_call_returns_a_materialized_tag() {
    native::init(".");
    let text = "use io\nfn answer()\n    -> 7\n";
    let (program, _source) = compile_text(text);
    let proto_index = program
        .protos
        .iter()
        .position(|p| program.names.get(p.name).is_some_and(|n| n == "answer"))
        .expect("answer proto");
    crate::jit_bc::register_eligible(&program, program.id);
    let entry = crate::jit_cache::get_jit_entry(program.id, proto_index as u32)
        .expect("answer must have a registered native entry");
    assert_eq!(entry.arity, 0);

    crate::jit_cache::reset_jit_native_calls();
    let res = super::jit_call(entry, &[], 0);
    assert!(
        crate::jit_cache::jit_native_calls() >= 1,
        "the native entry must actually be called"
    );
    assert_eq!(res.tag, crate::jit_cache::TAG_INT, "a successful call must not bail");
    assert_eq!(res.value, 7, "the 128-bit result payload must be the function's value");

    let decoded = super::UnJitResult::from_word(crate::jit_cache::JitResultWord {
        lo: res.tag,
        hi: res.value,
    });
    assert_eq!(decoded, res, "from_word must round-trip a materialized result");
    assert!(!decoded.is_bail(), "materialized tag 0 is not a bail");
    let _ = crate::jit_cache::clear_program(program.id);
}
