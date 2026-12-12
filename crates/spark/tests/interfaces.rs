//! Interfaces: `interface`, `implements`, interface handles and the
//! checks of implementing scripts (see "Interfaces" in
//! `docs/spark/spec.md`).

use spark::{HostRegistry, SourceMap, compile_with_imports, render_all};

const SHARED: &str = "\
interface Damageable {
    fn hurt(amount: float)
    fn alive() -> bool
}
";

fn registry() -> HostRegistry<()> {
    let mut r = HostRegistry::new();
    r.register_standard_hooks().unwrap();
    r.enable_script_handles(|_, _, _| Ok(spark::Value::Unit));
    r
}

fn compile(main: &str, extra: &[(&str, &str)]) -> Result<spark::Module<()>, String> {
    let mut files = SourceMap::new().with("shared.spk", SHARED);
    for &(p, s) in extra {
        files = files.with(p, s);
    }
    let reg = registry();
    compile_with_imports(main, "main.spk", &reg, &mut files)
        .map_err(|d| render_all(&d, main, "main.spk"))
}

#[test]
fn a_script_implements_an_interface_and_others_call_it_through_handles() {
    let barrel = "\
import \"shared.spk\"
implements shared.Damageable
var hp = 3.0
pub fn hurt(amount: float) { hp -= amount }
pub fn alive() -> bool { return hp > 0.0 }
";
    let m = compile(barrel, &[]).unwrap();
    assert_eq!(
        m.interface().implements,
        vec!["shared.spk#Damageable".to_string()]
    );
    let sword = "\
import \"shared.spk\"
import \"barrel.spk\"
var hits = 0
fn on_collision(other: entity) {
    let d = other.script(shared.Damageable)
    if d.valid() and d.alive() {
        d.hurt(1.5)
        hits += 1
    }
    let typed: shared.Damageable = other.script(barrel)
    typed.hurt(0.5)
    if typed == d { print(typed.entity) }
}
";
    if let Err(e) = compile(sword, &[("barrel.spk", barrel)]) {
        panic!("{e}");
    }
}

#[test]
fn implementing_scripts_must_match_the_interface() {
    let err = |src: &str, needle: &str| {
        let e = compile(src, &[]).expect_err("should fail");
        assert!(e.contains(needle), "no {needle:?} in:\n{e}");
    };
    err(
        "import \"shared.spk\"\nimplements shared.Damageable\npub fn hurt(amount: float) {}",
        "has no `alive`",
    );
    err(
        "import \"shared.spk\"\nimplements shared.Damageable\npub fn hurt(amount: int) {}\npub fn alive() -> bool { return true }",
        "does not match the interface `Damageable`",
    );
    err(
        "import \"shared.spk\"\nimplements shared.Damageable\nfn hurt(amount: float) {}\npub fn alive() -> bool { return true }",
        "must be a `pub fn`",
    );
    err(
        "import \"shared.spk\"\nimplements shared.Damagable\nvar x = 1",
        "unknown interface `Damagable`",
    );
    err(
        "import \"shared.spk\"\nfn f(e: entity) { e.script(shared.Damageable).explode() }",
        "explode",
    );
    err(
        "interface Bad { fn f(cb: fn()) }\nvar x = 1",
        "function values cannot be used in interfaces",
    );
    err(
        "import \"shared.spk\"\nexport var target: shared.Damageable",
        "interface",
    );
    // An interface handle is not a handle of one implementing script.
    let other = "import \"shared.spk\"\nimplements shared.Damageable\npub fn hurt(amount: float) {}\npub fn alive() -> bool { return true }";
    let e = compile(
        "import \"shared.spk\"\nimport \"other.spk\"\nfn f(e: entity) { let o: other = e.script(shared.Damageable) }",
        &[("other.spk", other)],
    )
    .expect_err("an interface handle is not an `other` handle");
    assert!(e.contains("mismatched") || e.contains("expected"), "{e}");
}

#[test]
fn interfaces_declared_in_the_script_itself_work_without_imports() {
    let src = "\
interface Usable { fn use_it(by: entity) -> str }
implements Usable
pub fn use_it(by: entity) -> str { return \"used\" }
fn poke(e: entity) -> str { return e.script(Usable).use_it(self) }
";
    let m = compile(src, &[]).unwrap();
    assert_eq!(m.interface().implements.len(), 1);
}
