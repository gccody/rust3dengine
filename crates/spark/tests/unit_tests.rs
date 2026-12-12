//! Unit tests written in Spark: `test "name" { ... }` blocks, the
//! `assert_eq`/`assert_ne` builtins and `CompileOptions::tests` (see
//! "Tests" in `docs/spark/spec.md`).

use spark::{
    CompileOptions, HostRegistry, Instance, Module, SourceMap, Vm, compile_with_imports,
    compile_with_options, render_all,
};
use std::rc::Rc;

fn registry() -> HostRegistry<()> {
    let mut r = HostRegistry::new();
    r.register_standard_hooks().unwrap();
    r
}

fn files() -> SourceMap {
    SourceMap::new().with(
        "lib/math2.spk",
        "fn double(x: int) -> int { return x * 2 }\ntest \"broken, but not compiled here\" {\n    assert_eq(double(2), \"four\")\n}\n",
    )
}

fn with_tests(src: &str) -> Result<Module<()>, String> {
    compile_with_options(
        src,
        "main.spk",
        &registry(),
        &mut files(),
        &CompileOptions { tests: true },
    )
    .map_err(|d| render_all(&d, src, "main.spk"))
}

fn without_tests(src: &str) -> Result<Module<()>, String> {
    compile_with_imports(src, "main.spk", &registry(), &mut files())
        .map_err(|d| render_all(&d, src, "main.spk"))
}

/// Runs test `name` of `m`: `Ok` when it passes, else the error message.
fn run(m: &Rc<Module<()>>, name: &str) -> Result<(), String> {
    let info = m
        .tests()
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no test `{name}`"));
    let mut vm = Vm::new();
    let mut inst = Instance::new(Rc::clone(m), 1);
    inst.init_globals(&mut vm, &mut ()).map_err(|e| e.message)?;
    inst.call(&mut vm, &info.function, &[], &mut ())
        .map(|_| ())
        .map_err(|e| format!("{} (line {})", e.message, e.span.map_or(0, |s| s.line)))
}

const SRC: &str = "\
import \"lib/math2.spk\"
var total = 0
fn add(n: int) { total += n }
test \"adds up\" {
    add(2)
    add(3)
    assert_eq(total, 5)
    assert_ne(total, 4)
}
test \"strings and floats\" {
    assert_eq(f\"{1 + 1}\", \"2\")
    assert_eq(0.5 + 0.25, 0.75)
    assert_eq(math2.double(4), 8, \"imported code is testable\")
}
test \"fails on purpose\" {
    add(1)
    assert_eq(total, 2, \"one coin\")
}
test \"plain assert\" {
    assert(total == 1, \"total starts at zero\")
}
";

#[test]
fn tests_run_one_by_one_and_failures_say_what_differed() {
    let m = Rc::new(with_tests(SRC).unwrap());
    let names: Vec<(&str, u32)> = m
        .tests()
        .iter()
        .map(|t| (t.name.as_str(), t.line))
        .collect();
    assert_eq!(
        names,
        [
            ("adds up", 4),
            ("strings and floats", 10),
            ("fails on purpose", 15),
            ("plain assert", 19),
        ]
    );
    assert_eq!(m.tests()[0].function, "test \"adds up\"");
    run(&m, "adds up").unwrap();
    run(&m, "strings and floats").unwrap();
    assert_eq!(
        run(&m, "fails on purpose").unwrap_err(),
        "assert_eq failed: the values differ: one coin\n  left:  1\n  right: 2 (line 17)"
    );
    assert_eq!(
        run(&m, "plain assert").unwrap_err(),
        "assertion failed: total starts at zero (line 20)"
    );
}

#[test]
fn assert_ne_and_quoted_strings_in_failures() {
    let m = Rc::new(
        with_tests(
            "test \"names\" {\n    assert_eq(\"Ann\", \"Bob\")\n}\ntest \"same\" {\n    assert_ne([1, 2], [1, 2])\n}\n",
        )
        .unwrap(),
    );
    assert_eq!(
        run(&m, "names").unwrap_err(),
        "assert_eq failed: the values differ\n  left:  \"Ann\"\n  right: \"Bob\" (line 2)"
    );
    assert!(
        run(&m, "same")
            .unwrap_err()
            .starts_with("assert_ne failed: the values are equal\n  left:  [1, 2]"),
    );
}

#[test]
fn a_normal_compile_leaves_tests_out_entirely() {
    // A broken test does not stop the game from compiling, and the module
    // has no trace of the tests.
    let src = format!("{SRC}test \"broken\" {{\n    assert_eq(1, \"one\")\n}}\n");
    let m = without_tests(&src).unwrap();
    assert!(m.tests().is_empty());
    assert!(m.function_names().all(|n| !n.starts_with("test")));
    let e = with_tests(&src).unwrap_err();
    assert!(e.contains("expected `int`, found `str`"), "{e}");
}

#[test]
fn test_blocks_are_checked() {
    let err = |src: &str| with_tests(src).unwrap_err();
    let e = err("test \"a\" { }\ntest \"a\" { }\n");
    assert!(e.contains("two tests are named `a`"), "{e}");
    let e = err("test \"\" { }\n");
    assert!(e.contains("a test needs a name on one line"), "{e}");
    let e = err(&format!("test \"{}\" {{ }}\n", "x".repeat(300)));
    assert!(e.contains("a test needs a name on one line"), "{e}");
    let e = err("test \"no block\"\n");
    assert!(e.contains("expected `{` after the test name"), "{e}");
    let e = err("test \"t\" {\n    assert_eq(1)\n}\n");
    assert!(e.contains("`assert_eq` expects two values"), "{e}");
    let e = err("test \"t\" {\n    assert_eq(1, 2.5)\n}\n");
    assert!(e.contains("expected `int`, found `float`"), "{e}");
    let e = err("fn f() { }\ntest \"t\" {\n    assert_eq(f, f)\n}\n");
    assert!(
        e.contains("`assert_eq` cannot compare values of type"),
        "{e}"
    );
    let e = err("test \"t\" {\n    assert_eq(1, 1, 3)\n}\n");
    assert!(e.contains("expected `str`, found `int`"), "{e}");
    let e = err("test \"t\" {\n    wait(1.0)\n}\n");
    assert!(e.contains("a test cannot wait: it waits on line 2"), "{e}");
    // `test` stays an ordinary name elsewhere.
    let m = with_tests(
        "var test = 1\nfn tests() -> int { let test = 2\n    return test }\ntest \"names\" {\n    assert_eq(test + tests(), 3)\n}\n",
    )
    .unwrap();
    run(&Rc::new(m), "names").unwrap();
}

#[test]
fn tests_do_not_make_a_module_a_script_and_cannot_be_called() {
    // Tests of a module stay out of the modules that import it.
    let m = Rc::new(
        with_tests(
            "import \"lib/math2.spk\"\ntest \"x\" {\n    assert_eq(math2.double(1), 2)\n}\n",
        )
        .unwrap(),
    );
    assert_eq!(m.tests().len(), 1);
    run(&m, "x").unwrap();
    assert!(m.interface().variables.is_empty());
    let (program, diags) = spark::parser::parse("test \"t\" { }\nfn f() { }\n");
    assert!(diags.is_empty());
    assert!(!program.is_script());
    assert_eq!(program.tests().map(|(n, _)| n).collect::<Vec<_>>(), ["t"]);
}
