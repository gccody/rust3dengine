//! `import`: namespaced functions, constants and types from other modules,
//! cycles, missing files and symbols, error folding, runtime error
//! locations, dependencies and hot reload with changed struct layouts.

mod common;

use common::*;
use spark::{Diagnostic, Instance, Module, SourceMap, Value, Vm, compile_with_imports, render_all};
use std::rc::Rc;

const UTIL: &str = "\
const MAX = 10
const ORIGIN = Point { }
struct Point {
    x: float
    y: float
    fn len() -> float { return math.sqrt(this.x * this.x + this.y * this.y) }
}
enum Shape { Dot, Circle(float) }
fn lerp(a: float, b: float, t: float) -> float { return a + (b - a) * t }
fn area(s: Shape) -> float {
    match s {
        Dot => return 0.0
        Circle(r) => return 3.0 * r * r
    }
}
fn fail(n: int) -> int { return 10 / n }
";

fn files() -> SourceMap {
    SourceMap::new().with("scripts/util.spk", UTIL)
}

fn build(src: &str, files: &mut SourceMap) -> Result<Rc<Module<World>>, Vec<Diagnostic>> {
    let (reg, _) = registry();
    compile_with_imports(src, "scripts/main.spk", &reg, files).map(Rc::new)
}

fn build_ok(src: &str, files: &mut SourceMap) -> Rc<Module<World>> {
    match build(src, files) {
        Ok(m) => m,
        Err(d) => panic!("compilation failed:\n{}", render_all(&d, src, "main.spk")),
    }
}

fn build_err(src: &str, files: &mut SourceMap) -> Vec<Diagnostic> {
    match build(src, files) {
        Ok(_) => panic!("expected an error"),
        Err(d) => d,
    }
}

fn run(m: &Rc<Module<World>>, f: &str) -> Result<Value, spark::RuntimeError> {
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(Rc::clone(m), SELF);
    inst.init_globals(&mut vm, &mut world)?;
    inst.call(&mut vm, f, &[], &mut world)
}

#[test]
fn functions_constants_and_types_are_namespaced() {
    let m = build_ok(
        "import \"scripts/util.spk\"\n\
         var p: util.Point\n\
         fn f() -> str {\n p = util.Point { x: 3.0, y: 4.0 }\n let s = util.Shape.Circle(2.0)\n let d = util.Shape.Dot\n\
         return f\"{util.lerp(0.0, 10.0, 0.5)} {util.MAX} {p.len()} {util.area(s)} {util.area(d)} {util.ORIGIN} {s}\"\n}",
        &mut files(),
    );
    assert_eq!(
        run(&m, "f").unwrap(),
        Value::str("5.0 10 5.0 12.0 0.0 Point { x: 0.0, y: 0.0 } Shape.Circle(2.0)")
    );
    assert_eq!(m.dependencies().len(), 1);
    assert_eq!(m.dependencies()[0].path, "scripts/util.spk");
    // Only the script's own functions are listed.
    assert_eq!(m.function_names().collect::<Vec<_>>(), vec!["f"]);
}

#[test]
fn aliases_and_matching_imported_enums() {
    let m = build_ok(
        "import \"scripts/util.spk\" as u\n\
         fn f() -> float {\n let s = u.Shape.Circle(1.0)\n match s {\n  u.Shape.Dot => return 0.0\n  Circle(r) => return r + float(u.MAX)\n }\n}",
        &mut files(),
    );
    assert_eq!(run(&m, "f").unwrap(), Value::Float(11.0));
}

#[test]
fn transitive_and_diamond_imports() {
    let mut files = SourceMap::new()
        .with(
            "lib/base.spk",
            "const SCALE = 2\nfn twice(n: int) -> int { return n * SCALE }",
        )
        .with(
            "lib/a.spk",
            "import \"lib/base.spk\"\nfn a(n: int) -> int { return base.twice(n) + 1 }",
        )
        .with(
            "lib/b.spk",
            "import \"lib/base.spk\"\nfn b(n: int) -> int { return base.twice(n) + 2 }",
        );
    let m = build_ok(
        "import \"lib/a.spk\"\nimport \"lib/b.spk\"\nfn f() -> int { return a.a(1) * 10 + b.b(1) }",
        &mut files,
    );
    assert_eq!(run(&m, "f").unwrap(), Value::Int(34));
    let deps: Vec<&str> = m.dependencies().iter().map(|d| d.path.as_str()).collect();
    assert_eq!(deps, vec!["lib/a.spk", "lib/b.spk", "lib/base.spk"]);
    // `base` is not visible to the root without importing it.
    let d = build_err(
        "import \"lib/a.spk\"\nfn f() -> int { return base.twice(1) }",
        &mut files,
    );
    assert!(
        d[0].message.contains("unknown variable or module `base`"),
        "{d:?}"
    );
}

#[test]
fn import_cycles_are_reported() {
    let mut files = SourceMap::new()
        .with("a.spk", "import \"b.spk\"\nfn fa() { }")
        .with("b.spk", "import \"a.spk\"\nfn fb() { }");
    let d = build_err("import \"a.spk\"", &mut files);
    assert_eq!(d[0].message, "imported module `a.spk` has an error");
    assert!(
        d[0].notes
            .iter()
            .any(|n| n.contains("import cycle: a.spk -> b.spk -> a.spk")),
        "{d:?}"
    );
    assert_eq!((d[0].span.line, d[0].span.col), (1, 1));
}

#[test]
fn missing_files_and_symbols() {
    let d = build_err("import \"scripts/nope.spk\"", &mut files());
    assert_eq!(
        d[0].message,
        "cannot import `scripts/nope.spk`: file not found"
    );
    let d = build_err(
        "import \"scripts/util.spk\"\nfn f() -> float { return util.lerpp(1.0, 2.0, 0.5) }",
        &mut files(),
    );
    assert_eq!(d[0].message, "module `util` has no function named `lerpp`");
    assert!(
        d[0].notes
            .iter()
            .any(|n| n.contains("did you mean `lerp`?"))
    );
    let d = build_err(
        "import \"scripts/util.spk\"\nfn f() -> int { return util.MAXX }",
        &mut files(),
    );
    assert_eq!(d[0].message, "module `util` has no constant named `MAXX`");
    assert!(d[0].notes.iter().any(|n| n.contains("did you mean `MAX`?")));
    let d = build_err(
        "import \"scripts/util.spk\"\nvar p: util.Pointt",
        &mut files(),
    );
    assert_eq!(d[0].message, "unknown type `Pointt` in module `util`");
    let d = build_err(
        "import \"scripts/util.spk\"\nfn f() { let p = util.Pt { x: 1.0 } }",
        &mut files(),
    );
    assert_eq!(d[0].message, "unknown struct `util.Pt`");
    let d = build_err(
        "import \"scripts/9.spk\"",
        &mut SourceMap::new().with("scripts/9.spk", ""),
    );
    assert!(
        d[0].message.contains("cannot derive a module name"),
        "{d:?}"
    );
    let d = build_err("import \"scripts/util.spk\" as math", &mut files());
    assert!(d[0].message.contains("the name is reserved"), "{d:?}");
    let d = build_err(
        "import \"scripts/util.spk\"\nimport \"scripts/util.spk\"",
        &mut files(),
    );
    assert!(d[0].message.contains("imported twice"), "{d:?}");
}

#[test]
fn errors_in_imported_modules_are_reported_at_the_import() {
    let mut files = SourceMap::new().with("lib/bad.spk", "fn f() -> int {\n return nope\n}");
    let d = build_err("\n\nimport \"lib/bad.spk\"\nfn g() { }", &mut files);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].message, "imported module `lib/bad.spk` has an error");
    assert_eq!(d[0].span.line, 3);
    assert_eq!(d[0].notes[0], "lib/bad.spk:2:9: unknown variable `nope`");
    // Members missing because of the module's own errors are not reported
    // a second time.
    let mut files = SourceMap::new().with("lib/half.spk", "const A = nope\nstruct S { x: nope }");
    let d = build_err(
        "import \"lib/half.spk\"\nvar s: half.S\nfn f() -> int { return half.A + half.g() }",
        &mut files,
    );
    assert_eq!(d.len(), 1, "{d:?}");
    let mut files = SourceMap::new().with("lib/syn.spk", "fn f( { }");
    let d = build_err("import \"lib/syn.spk\"", &mut files);
    assert!(d[0].notes[0].starts_with("lib/syn.spk:1:7:"), "{d:?}");
}

#[test]
fn files_with_variables_are_scripts_not_modules() {
    // Variables make a file a script: per-instance state attached to
    // entities. Importing it gives its handle type, not its functions.
    let mut files = SourceMap::new().with(
        "lib/state.spk",
        "var count = 0\nexport var speed = 1.0\nfn helper() -> int { return 1 }",
    );
    let d = build_err(
        "import \"lib/state.spk\"\nfn f() -> int { return state.helper() }",
        &mut files,
    );
    assert!(d[0].message.contains("`state` is a script"), "{d:?}");
    let m = build_ok(
        "import \"lib/state.spk\"\nfn f(e: entity) -> float { return e.script(state).speed }",
        &mut files,
    );
    assert!(m.dependencies().iter().any(|d| d.path == "lib/state.spk"));
}

#[test]
fn types_from_an_imported_script_point_to_modules() {
    // A struct declared in a script is not shareable: every type position
    // (annotations, struct literals, interfaces) says why and what to do.
    let mut files = SourceMap::new().with(
        "lib/hits.spk",
        "export var hp = 10\nstruct Hit { amount: int }\ninterface Hurtable { fn hurt(n: int) }",
    );
    for src in [
        "import \"lib/hits.spk\"\nvar h: hits.Hit",
        "import \"lib/hits.spk\"\nfn f() { let h = hits.Hit { amount: 1 } }",
        "import \"lib/hits.spk\"\nfn f(e: entity) { let h = e.script(hits.Hurtable) }",
    ] {
        let d = build_err(src, &mut files);
        assert!(
            d[0].message == "`hits` is a script; put shared types in a module",
            "{src}: {d:?}"
        );
        assert!(
            d[0].notes
                .iter()
                .any(|n| n.starts_with("help:") && n.contains("hits_types.spk")),
            "{d:?}"
        );
    }
    // A plain typo still gets the ordinary message with a suggestion.
    let d = build_err("import \"lib/hits.spk\"\nvar h: hitz.Hit", &mut files);
    assert!(d[0].message.contains("unknown module `hitz`"), "{d:?}");
}

#[test]
fn imported_module_constants_must_be_plain_values() {
    let mut files = SourceMap::new().with("lib/consts.spk", "let ok = 3\nlet bad = [1]");
    let d = build_err("import \"lib/consts.spk\"", &mut files);
    let notes = d[0].notes.join("\n");
    assert!(
        notes.contains("constant `bad` cannot be an array or a map"),
        "{notes}"
    );
    assert!(!notes.contains("`ok`"), "{notes}");
}

#[test]
fn runtime_errors_in_imported_functions_name_their_file() {
    let m = build_ok(
        "import \"scripts/util.spk\"\nfn f() -> int { return util.fail(0) }",
        &mut files(),
    );
    let e = run(&m, "f").unwrap_err();
    assert_eq!(e.message, "integer division by zero");
    assert_eq!(e.path, "scripts/util.spk");
    assert_eq!(e.trace[0].function, "util.fail");
    assert_eq!(e.trace[0].path, "scripts/util.spk");
    assert_eq!(e.trace[1].function, "f");
    assert_eq!(e.trace[1].path, "scripts/main.spk");
    let text = e.to_string();
    assert!(
        text.contains("at util.fail (scripts/util.spk:16:"),
        "{text}"
    );
    assert!(text.contains("at f (scripts/main.spk:2:"), "{text}");
}

#[test]
fn scripts_without_a_resolver_cannot_import() {
    let d = compile_errs("import \"x.spk\"");
    assert!(
        d[0].message.contains("this host does not support imports"),
        "{d:?}"
    );
}

#[test]
fn struct_types_are_shared_by_value_across_modules() {
    let mut files = SourceMap::new()
        .with("lib/types.spk", "struct Hit { amount: int\n crit: bool = false }")
        .with("lib/logic.spk", "import \"lib/types.spk\"\nfn double(h: types.Hit) -> types.Hit { return types.Hit { amount: h.amount * 2, crit: h.crit } }");
    let m = build_ok(
        "import \"lib/types.spk\"\nimport \"lib/logic.spk\"\nfn f() -> str {\n let h = types.Hit { amount: 4, crit: true }\n let d = logic.double(h)\n return str(d) + \" \" + str(d == types.Hit { amount: 8, crit: true })\n}",
        &mut files,
    );
    assert_eq!(
        run(&m, "f").unwrap(),
        Value::str("Hit { amount: 8, crit: true } true")
    );
}

#[test]
fn hot_reload_migrates_changed_struct_layouts() {
    let types_v1 = "struct Stats { hp: int = 100\n speed: float = 1.0\n name: str = \"a\" }\nenum Mode { Walk, Run(float) }";
    let types_v2 = "struct Stats { hp: int = 100\n armor: int = 5\n name: [int]\n speed: float = 9.0 }\nenum Mode { Run(float), Walk, Fly }";
    let script = "import \"lib/types.spk\"\nvar stats: types.Stats\nvar list: [types.Stats]\nvar mode = types.Mode.Run(2.5)\nvar keep = 3\n\
                  fn hit() { stats.hp -= 30\n stats.speed = 4.0\n list.push(stats) }";
    let mut v1 = SourceMap::new().with("lib/types.spk", types_v1);
    let m1 = build_ok(script, &mut v1);
    let mut vm = Vm::new();
    let mut world = World::new();
    let mut inst = Instance::new(m1, SELF);
    inst.init_globals(&mut vm, &mut world).unwrap();
    inst.call(&mut vm, "hit", &[], &mut world).unwrap();

    let mut v2 = SourceMap::new().with("lib/types.spk", types_v2);
    let m2 = build_ok(script, &mut v2);
    let (inst2, report) = inst.migrate(m2, &mut vm, &mut world).unwrap();
    assert_eq!(report.preserved, vec!["keep".to_string()]);
    let mut migrated = report.migrated.clone();
    migrated.sort();
    assert_eq!(migrated, vec!["list", "mode", "stats"]);
    assert!(report.reset.is_empty(), "{report:?}");
    // One note per variable, each change described once per type (not once
    // per array element).
    assert_eq!(
        report.notes,
        vec![
            "`stats`: `Stats.armor` was added; `Stats.name` was reset (its type changed to `[int]`)"
                .to_string(),
            "`list`: `Stats.armor` was added; `Stats.name` was reset (its type changed to `[int]`)"
                .to_string(),
        ],
        "{report:?}"
    );
    assert_eq!(
        inst2.get_global("stats").unwrap().to_string(),
        "Stats { hp: 70, armor: 5, name: [], speed: 4.0 }"
    );
    assert_eq!(
        inst2.get_global("list").unwrap().to_string(),
        "[Stats { hp: 70, armor: 5, name: [], speed: 4.0 }]"
    );
    assert_eq!(
        inst2.get_global("mode").unwrap().to_string(),
        "Mode.Run(2.5)"
    );

    // An enum whose current variant disappeared is reset.
    let types_v3 = "struct Stats { hp: int\n speed: float }\nenum Mode { Walk, Fly }";
    let mut v3 = SourceMap::new().with("lib/types.spk", types_v3);
    let m3 = build_ok(
        script
            .replace("types.Mode.Run(2.5)", "types.Mode.Fly")
            .as_str(),
        &mut v3,
    );
    let (inst3, report) = inst2.migrate(m3, &mut vm, &mut world).unwrap();
    assert_eq!(report.reset, vec!["mode".to_string()]);
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.starts_with("`stats`:") && n.contains("`Stats.armor` was removed")),
        "{report:?}"
    );
    assert_eq!(inst3.get_global("mode").unwrap().to_string(), "Mode.Fly");
    assert_eq!(
        inst3.get_global("stats").unwrap().to_string(),
        "Stats { hp: 70, speed: 4.0 }"
    );
}

#[test]
fn module_names_cannot_be_shadowed_by_variables() {
    let d = build_err(
        "import \"scripts/util.spk\"\nfn f() { let util = 3 }",
        &mut files(),
    );
    assert!(d[0].message.contains("`util` is a module name"), "{d:?}");
    let d = build_err("import \"scripts/util.spk\"\nfn util() { }", &mut files());
    assert!(
        d[0].message.contains("conflicts with an imported module"),
        "{d:?}"
    );
}

#[test]
fn string_constants_list_the_literals_of_the_script_and_its_imports() {
    let mut f = SourceMap::new().with(
        "scripts/names.spk",
        "const BOSS = \"prefabs/boss.prefab.ron\"\nfn crate_path() -> str { return \"prefabs/crate.prefab.ron\" }\n",
    );
    let m = build_ok(
        "import \"scripts/names.spk\" as names\n\
         var cars = [\"prefabs/van.prefab.ron\", \"prefabs/tow.prefab.ron\"]\n\
         var title = \"Town\"\n\
         fn pick(i: int) -> str {\n\
             if i == 0 { return names.BOSS }\n\
             if i == 1 { return names.crate_path() }\n\
             return \"prefabs/\" + \"built.prefab.ron\"\n\
         }\n",
        &mut f,
    );
    let strings: Vec<String> = m.string_constants().iter().map(|s| s.to_string()).collect();
    for expected in [
        "Town",
        "prefabs/van.prefab.ron",
        "prefabs/tow.prefab.ron",
        "prefabs/boss.prefab.ron",
        "prefabs/crate.prefab.ron",
        // Concatenated literals are folded into one constant.
        "prefabs/built.prefab.ron",
    ] {
        assert!(
            strings.iter().any(|s| s == expected),
            "{expected} in {strings:?}"
        );
    }
    let mut sorted = strings.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(strings, sorted, "sorted and deduplicated");
}
