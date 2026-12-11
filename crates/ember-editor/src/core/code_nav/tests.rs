use super::*;

const UTIL: &str =
    "// Doubles a number.\n// Used everywhere.\nfn twice(x: int) -> int {\n    return x * 2\n}\n";
const MAIN: &str = "import \"scripts/util.spk\"\nstruct P { x: int }\nfn on_start() {\n    let x = util.twice(2)\n    let p = P { x }\n    print(p.x + util.twice(x))\n}\n";
const OTHER: &str = "import \"scripts/util.spk\"\nfn on_update(dt: float) {\n    // twice in a comment is not a reference\n    print(util.twice(1))\n}\n";

fn core() -> (tempfile::TempDir, EditorCore) {
    let dir = tempfile::tempdir().unwrap();
    let mut core = EditorCore::open(dir.path(), true).unwrap();
    for (p, t) in [
        ("scripts/util.spk", UTIL),
        ("scripts/main.spk", MAIN),
        ("scripts/other.spk", OTHER),
    ] {
        core.write_script(p, t, false).unwrap();
    }
    (dir, core)
}

fn at(text: &str, word: &str, n: usize) -> usize {
    text.match_indices(word).nth(n).unwrap().0
}

#[test]
fn definitions_open_the_declaring_file_with_its_doc_comment() {
    let (_d, core) = core();
    let none = HashMap::new();
    let hit = core
        .script_symbol_at("scripts/main.spk", MAIN, at(MAIN, "twice", 0), &none)
        .unwrap()
        .unwrap();
    assert_eq!(hit.info.detail, "fn twice(x: int) -> int");
    let def = hit.info.definition.unwrap();
    assert_eq!(
        (def.path.as_str(), def.line, def.col),
        ("scripts/util.spk", 3, 4)
    );
    assert_eq!(
        hit.info.doc.as_deref(),
        Some("Doubles a number.\nUsed everywhere.")
    );
    // Nothing at a keyword.
    let kw = core
        .script_symbol_at("scripts/main.spk", MAIN, at(MAIN, "let", 0), &none)
        .unwrap();
    assert!(kw.is_none());
    assert!(
        core.script_symbol_at("scripts/main.spk", MAIN, MAIN.len() + 1, &none)
            .is_err()
    );
}

#[test]
fn references_span_the_project_and_skip_comments() {
    let (_d, core) = core();
    let none = HashMap::new();
    let (_, refs) = core
        .script_references("scripts/main.spk", MAIN, at(MAIN, "twice", 0), &none)
        .unwrap()
        .unwrap();
    let places: Vec<(&str, usize, bool)> = refs
        .iter()
        .map(|r| (r.location.path.as_str(), r.location.line, r.declaration))
        .collect();
    assert_eq!(
        places,
        [
            ("scripts/main.spk", 4, false),
            ("scripts/main.spk", 6, false),
            ("scripts/other.spk", 4, false),
            ("scripts/util.spk", 3, true),
        ]
    );
    assert_eq!(refs[2].text, "print(util.twice(1))");
    // A local stays in its file, and the field `x` is another symbol.
    let (_, refs) = core
        .script_references("scripts/main.spk", MAIN, at(MAIN, "x", 1), &none)
        .unwrap()
        .unwrap();
    assert_eq!(refs.len(), 3, "{refs:#?}");
    assert!(refs.iter().all(|r| r.location.path == "scripts/main.spk"));
}

#[test]
fn unsaved_buffers_are_what_queries_see() {
    let (_d, core) = core();
    let edited = OTHER.replace(
        "print(util.twice(1))",
        "print(util.twice(1) + util.twice(2))",
    );
    let overrides: HashMap<String, String> = [("scripts/other.spk".to_string(), edited)]
        .into_iter()
        .collect();
    let (_, refs) = core
        .script_references("scripts/util.spk", UTIL, at(UTIL, "twice", 0), &overrides)
        .unwrap()
        .unwrap();
    assert_eq!(
        refs.iter()
            .filter(|r| r.location.path == "scripts/other.spk")
            .count(),
        2
    );
}

#[test]
fn rename_across_files_is_one_undo_step() {
    let (dir, mut core) = core();
    let none = HashMap::new();
    let plan = core
        .plan_rename(
            "scripts/main.spk",
            MAIN,
            at(MAIN, "twice", 0),
            "double",
            &none,
        )
        .unwrap();
    assert_eq!(plan.files.len(), 3);
    assert_eq!(plan.count(), 4);
    assert!(plan.errors.is_empty(), "{:?}", plan.errors);
    let other = &plan
        .files
        .iter()
        .find(|f| f.path == "scripts/other.spk")
        .unwrap();
    assert!(
        other.after.contains("// twice in a comment"),
        "comments stay"
    );
    let disk: Vec<String> = plan.files.iter().map(|f| f.path.clone()).collect();
    core.apply_rename(&plan, &disk).unwrap();
    let read = |p: &str| std::fs::read_to_string(dir.path().join(p)).unwrap();
    assert!(read("scripts/util.spk").contains("fn double(x: int)"));
    assert!(read("scripts/main.spk").contains("util.double(x)"));
    assert!(core.check_all_scripts().is_empty());
    assert_eq!(
        core.history.undo_label().as_deref(),
        Some("Rename `twice` to `double` in 3 files")
    );
    core.undo().unwrap();
    assert_eq!(read("scripts/util.spk"), UTIL);
    assert_eq!(read("scripts/main.spk"), MAIN);
}

#[test]
fn rename_keeps_struct_shorthands_working() {
    let (_d, core) = core();
    let none = HashMap::new();
    // The local `x` read by the shorthand `P { x }`.
    let plan = core
        .plan_rename("scripts/main.spk", MAIN, at(MAIN, "x", 1), "n", &none)
        .unwrap();
    let after = &plan.files[0].after;
    assert!(after.contains("let n = util.twice(2)"), "{after}");
    assert!(after.contains("P { x: n }"), "{after}");
    assert!(after.contains("util.twice(n)"), "{after}");
    assert!(plan.errors.is_empty(), "{:?}", plan.errors);
    // The field: declaration, shorthand and `p.x`.
    let plan = core
        .plan_rename("scripts/main.spk", MAIN, at(MAIN, "x", 0), "px", &none)
        .unwrap();
    let after = &plan.files[0].after;
    assert!(after.contains("struct P { px: int }"), "{after}");
    assert!(after.contains("P { px: x }"), "{after}");
    assert!(after.contains("print(p.px + "), "{after}");
}

#[test]
fn rename_refuses_bad_names_engine_symbols_and_reports_clashes() {
    let (_d, core) = core();
    let none = HashMap::new();
    let err = |name: &str, off: usize| {
        core.plan_rename("scripts/main.spk", MAIN, off, name, &none)
            .unwrap_err()
            .to_string()
    };
    let x = at(MAIN, "x", 1);
    assert!(err("2x", x).contains("not a name"));
    assert!(err("while", x).contains("keyword"));
    assert!(err("vec3", x).contains("built-in type"));
    assert!(err("y", at(MAIN, "print", 0)).contains("engine API"));
    assert!(err("y", at(MAIN, "util", 1)).contains("module"));
    // `p` already exists in that scope.
    let plan = core
        .plan_rename("scripts/main.spk", MAIN, x, "p", &none)
        .unwrap();
    assert!(!plan.errors.is_empty());
}

#[test]
fn doc_comments_are_the_comment_lines_right_above() {
    let t = "// a\n\n// b\n//  c\nfn f() {}\n";
    assert_eq!(doc_comment(t, 5).as_deref(), Some("b\nc"));
    assert_eq!(doc_comment(t, 1), None);
    assert_eq!(doc_comment("fn f() {}", 1), None);
}
