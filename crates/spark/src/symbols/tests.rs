use super::*;
use crate::modules::SourceMap;
use crate::types::Type;
use crate::value::Value;

fn registry() -> HostRegistry<()> {
    let mut reg: HostRegistry<()> = HostRegistry::new();
    reg.property(
        Type::Entity,
        "position",
        Type::Vec3,
        |_: &mut (), _: &[Value]| Ok(Value::Unit),
        |_: &mut (), _: &[Value]| Ok(Value::Unit),
    )
    .unwrap();
    reg.method(
        Type::Entity,
        "look_at",
        &[Type::Vec3],
        Type::Unit,
        |_: &mut (), _: &[Value]| Ok(Value::Unit),
    )
    .unwrap();
    reg.function(
        "audio",
        "play",
        &[Type::Str],
        Type::Unit,
        |_: &mut (), _: &[Value]| Ok(Value::Unit),
    )
    .unwrap();
    reg.register_standard_hooks().unwrap();
    reg
}

const UTIL: &str = "const LIMIT = 3\nstruct Box { w: int }\nenum Mode { On, Off }\nfn twice(x: int) -> int {\n    return x * 2\n}\n";

fn index(src: &str) -> SymbolIndex {
    let mut files = SourceMap::new().with("scripts/util.spk", UTIL);
    index_symbols(src, "scripts/main.spk", &registry(), &mut files)
}

/// The key of the occurrence at the `n`th match of `word` in `src`.
fn key_at(ix: &SymbolIndex, src: &str, word: &str, n: usize) -> SymbolKey {
    let at = src.match_indices(word).nth(n).expect("word").0;
    ix.at(at).expect("occurrence").key.clone()
}

/// Start offsets of the occurrences of `key`.
fn starts(ix: &SymbolIndex, key: &SymbolKey) -> Vec<u32> {
    ix.references(key).map(|o| o.span.start).collect()
}

#[test]
fn locals_resolve_to_their_own_declaration() {
    let src = "fn on_update(dt: float) {\n    var speed = 2.0\n    speed += dt\n    if true {\n        let speed = 1\n        print(speed)\n    }\n    print(speed)\n}\n";
    let ix = index(src);
    let outer = key_at(&ix, src, "speed", 0);
    assert_eq!(outer.kind, SymbolKind::Local);
    let inner = key_at(&ix, src, "speed", 2);
    assert_ne!(outer, inner, "the shadowing local is another symbol");
    assert_eq!(starts(&ix, &outer).len(), 3, "declaration, +=, last print");
    assert_eq!(starts(&ix, &inner).len(), 2);
    let decl = ix.symbol(&outer).unwrap();
    assert_eq!(decl.detail, "var speed: float");
    let dt = key_at(&ix, src, "dt", 1);
    assert_eq!(dt.kind, SymbolKind::Parameter);
    assert_eq!(
        ix.symbol(&dt).unwrap().span.unwrap().start as usize,
        src.find("dt").unwrap()
    );
}

#[test]
fn functions_globals_and_types_of_the_file() {
    let src = "export var hp: int = 3\nstruct P { x: float }\nenum S { A, B(int) }\nfn hit(n: int) -> int {\n    hp -= n\n    return hp\n}\nfn on_start() {\n    let p = P { x: 1.0 }\n    print(p.x)\n    let s = S.B(hit(1))\n    match s {\n        S.A => print(1),\n        B(v) => print(v),\n    }\n}\n";
    let ix = index(src);
    let hp = key_at(&ix, src, "hp", 0);
    assert_eq!(hp.kind, SymbolKind::Global);
    assert_eq!(starts(&ix, &hp).len(), 3);
    assert_eq!(ix.symbol(&hp).unwrap().detail, "export var hp: int");

    let hit = key_at(&ix, src, "hit", 1);
    assert_eq!(hit.kind, SymbolKind::Function);
    assert_eq!(ix.symbol(&hit).unwrap().detail, "fn hit(n: int) -> int");
    assert_eq!(starts(&ix, &hit).len(), 2);

    let p = key_at(&ix, src, "P {", 1);
    assert_eq!((p.kind, p.name.as_str()), (SymbolKind::Struct, "P"));
    assert_eq!(starts(&ix, &p).len(), 2);
    let x = key_at(&ix, src, "x", 2);
    assert_eq!((x.kind, x.name.as_str()), (SymbolKind::Field, "P.x"));
    // Declaration, literal field name and `p.x`.
    assert_eq!(starts(&ix, &x).len(), 3);

    let b = key_at(&ix, src, "B", 1);
    assert_eq!((b.kind, b.name.as_str()), (SymbolKind::Variant, "S.B"));
    assert_eq!(
        starts(&ix, &b).len(),
        3,
        "declaration, constructor, pattern"
    );
    let s_ty = key_at(&ix, src, "S.A", 0);
    assert_eq!(s_ty.kind, SymbolKind::Enum);
}

#[test]
fn imported_symbols_point_into_their_module() {
    let src = "import \"scripts/util.spk\"\nfn on_start() {\n    let b = util.Box { w: util.LIMIT }\n    print(util.twice(b.w))\n    let m: util.Mode = util.Mode.On\n    print(m == util.Mode.Off)\n}\n";
    let ix = index(src);
    let twice = key_at(&ix, src, "twice", 0);
    assert_eq!(twice.kind, SymbolKind::Function);
    assert_eq!(twice.file, "scripts/util.spk");
    let decl = ix.symbol(&twice).unwrap();
    assert_eq!(decl.span.unwrap().line, 4, "declared in util.spk");
    let w = key_at(&ix, src, "w", 0);
    assert_eq!(
        (w.file.as_str(), w.name.as_str()),
        ("scripts/util.spk", "Box.w")
    );
    assert_eq!(starts(&ix, &w).len(), 2);
    let limit = key_at(&ix, src, "LIMIT", 0);
    assert_eq!(limit.kind, SymbolKind::Constant);
    let module = key_at(&ix, src, "util", 1);
    assert_eq!(module.kind, SymbolKind::Module);
    assert_eq!(module.file, "scripts/util.spk");
    // The import's path names the module too.
    assert_eq!(key_at(&ix, src, "scripts/util", 0), module);
    let mode = key_at(&ix, src, "Mode", 0);
    assert_eq!((mode.kind, mode.name.as_str()), (SymbolKind::Enum, "Mode"));
    assert_eq!(starts(&ix, &mode).len(), 3);
}

#[test]
fn engine_symbols_carry_their_api_names() {
    let src = "fn on_update(dt: float) {\n    audio.play(\"x\")\n    self.look_at(self.position)\n    print(math.sqrt(4.0))\n    let a = [1]\n    a.push(2)\n}\n";
    let ix = index(src);
    let play = key_at(&ix, src, "play", 0);
    assert_eq!(
        (play.kind, play.name.as_str()),
        (SymbolKind::HostFunction, "audio.play")
    );
    assert_eq!(ix.symbol(&play).unwrap().detail, "audio.play(str)");
    let look = key_at(&ix, src, "look_at", 0);
    assert_eq!(
        (look.kind, look.name.as_str()),
        (SymbolKind::HostMethod, "entity.look_at")
    );
    let pos = key_at(&ix, src, "position", 0);
    assert_eq!(pos.kind, SymbolKind::HostProperty);
    assert_eq!(ix.symbol(&pos).unwrap().detail, "entity.position: vec3");
    let sqrt = key_at(&ix, src, "sqrt", 0);
    assert_eq!(
        (sqrt.kind, sqrt.name.as_str()),
        (SymbolKind::Builtin, "math.sqrt")
    );
    let push = key_at(&ix, src, "push", 0);
    assert_eq!(push.name, "array.push");
    assert!(!push.kind.renamable() && push.kind.is_engine());
}

#[test]
fn methods_resolve_through_the_receiver_type() {
    let src = "struct V { x: float\n    fn twice() -> float { return this.x * 2.0 }\n}\nfn on_start() {\n    let v = V { x: 1.0 }\n    print(v.twice())\n}\n";
    let ix = index(src);
    let m = key_at(&ix, src, "twice", 1);
    assert_eq!((m.kind, m.name.as_str()), (SymbolKind::Method, "V.twice"));
    assert_eq!(starts(&ix, &m).len(), 2);
    assert_eq!(ix.symbol(&m).unwrap().detail, "fn V.twice() -> float");
}

#[test]
fn broken_code_is_still_indexed() {
    let src = "fn on_start() {\n    let n = 1\n    print(n + nope)\n    oops(n)\n}\n";
    let ix = index(src);
    let n = key_at(&ix, src, "n = 1", 0);
    assert_eq!(starts(&ix, &n).len(), 3);
    assert!(ix.at(src.find("nope").unwrap()).is_none());
}

#[test]
fn a_caret_after_the_name_finds_it() {
    let src = "fn f() {\n    let abc = 1\n    print(abc)\n}\n";
    let ix = index(src);
    let end = src.rfind("abc").unwrap() + 3;
    assert_eq!(ix.at(end).unwrap().key.kind, SymbolKind::Local);
}

const HEALTH: &str = "signal died(by: entity)\npub var health: float = 10.0\npub fn take_hit(n: float) {\n    health -= n\n    if health <= 0.0 {\n        died.emit(self)\n    }\n}\n";

fn handle_index(src: &str, path: &str) -> SymbolIndex {
    let mut reg = registry();
    reg.enable_script_handles(|_: &mut (), _, _| Ok(Value::Unit));
    let mut files = SourceMap::new().with("scripts/health.spk", HEALTH);
    index_symbols(src, path, &reg, &mut files)
}

#[test]
fn handle_members_and_signals_name_the_declaring_script() {
    let own = handle_index(HEALTH, "scripts/health.spk");
    let died = key_at(&own, HEALTH, "died", 0);
    assert_eq!(died.kind, SymbolKind::Signal);
    assert_eq!(died.file, "scripts/health.spk");
    assert_eq!(starts(&own, &died).len(), 2, "declaration and emit");
    assert_eq!(own.symbol(&died).unwrap().detail, "signal died(by: entity)");
    let take = key_at(&own, HEALTH, "take_hit", 0);

    let src = "import \"scripts/health.spk\"\nfn on_died(by: entity) {\n}\nfn on_start() {\n    let h = self.script(health)\n    h.take_hit(2.0)\n    h.health += 1.0\n    print(h.health)\n    h.died.connect(on_died)\n    self.script(health).died.connect(h.take_hit)\n}\n";
    let ix = handle_index(src, "scripts/grunt.spk");
    let call = key_at(&ix, src, "take_hit", 0);
    assert_eq!(
        call, take,
        "a call through a handle is the declaring script's function"
    );
    assert_eq!(starts(&ix, &take).len(), 2, "call and connected function");
    let hp = key_at(&ix, src, "health", 2);
    assert_eq!(
        (hp.kind, hp.file.as_str()),
        (SymbolKind::Global, "scripts/health.spk")
    );
    assert_eq!(starts(&ix, &hp).len(), 2, "compound assignment and read");
    assert_eq!(starts(&ix, &died).len(), 2, "both connects");
    assert!(
        ix.symbol(&take)
            .unwrap()
            .detail
            .contains("take_hit(n: float)"),
        "{:?}",
        ix.symbol(&take)
    );
}

#[test]
fn interfaces_are_symbols_in_declarations_implements_and_handles() {
    let shared = "interface Damageable {\n    fn hurt(amount: float)\n}\n";
    let src = "import \"scripts/shared.spk\"\nimplements shared.Damageable\npub fn hurt(amount: float) {\n}\nfn poke(e: entity) {\n    e.script(shared.Damageable).hurt(1.0)\n}\n";
    let mut reg = registry();
    reg.enable_script_handles(|_: &mut (), _, _| Ok(Value::Unit));
    let mut files = SourceMap::new().with("scripts/shared.spk", shared);
    let ix = index_symbols(src, "scripts/barrel.spk", &reg, &mut files);
    let key = key_at(&ix, src, "Damageable", 0);
    assert_eq!(key.kind, SymbolKind::Interface);
    assert_eq!(key.file, "scripts/shared.spk");
    assert_eq!(key_at(&ix, src, "Damageable", 1), key, "the handle's type");
    assert_eq!(starts(&ix, &key).len(), 2, "implements and script()");
    assert!(
        ix.symbol(&key).is_some_and(|s| s.span.is_some()),
        "goto works"
    );

    let mut files = SourceMap::new();
    let own = index_symbols(shared, "scripts/shared.spk", &reg, &mut files);
    let decl = key_at(&own, shared, "Damageable", 0);
    assert_eq!(decl, key, "the declaration has the same key");
    assert!(
        own.at(shared.find("Damageable").unwrap())
            .unwrap()
            .declaration
    );
}

#[test]
fn generic_declarations_collect_the_uses_of_every_instantiation() {
    let src = "struct Stack<T> {\n    items: [T]\n    mut fn push(v: T) { this.items.push(v) }\n}\nfn top<T>(s: Stack<T>) -> T {\n    let n = s.items.len()\n    return s.items[n - 1]\n}\nfn on_start() {\n    var a = Stack<int> { items: [] }\n    a.push(1)\n    var b: Stack<str> = Stack { items: [] }\n    b.push(\"x\")\n    print(top(a))\n    print(top<str>(b))\n}\n";
    let ix = index(src);
    let stack = key_at(&ix, src, "Stack", 0);
    assert_eq!(
        (stack.kind, stack.name.as_str()),
        (SymbolKind::Struct, "Stack")
    );
    assert_eq!(
        ix.symbol(&stack).unwrap().detail,
        "struct Stack<T> { items: [T] }"
    );
    // Declaration, `Stack<T>` in `top`, two literals and the annotation.
    assert_eq!(starts(&ix, &stack).len(), 5, "{:?}", starts(&ix, &stack));
    let push = key_at(&ix, src, "push", 2);
    assert_eq!(
        (push.kind, push.name.as_str()),
        (SymbolKind::Method, "Stack.push")
    );
    assert_eq!(starts(&ix, &push).len(), 3, "declaration and two calls");
    let items = key_at(&ix, src, "items", 0);
    assert_eq!(
        (items.kind, items.name.as_str()),
        (SymbolKind::Field, "Stack.items")
    );
    assert!(starts(&ix, &items).len() >= 6, "{:?}", starts(&ix, &items));
    let top = key_at(&ix, src, "top", 0);
    assert_eq!(top.kind, SymbolKind::Function);
    assert_eq!(
        ix.symbol(&top).unwrap().detail,
        "fn top<T>(s: Stack<T>) -> T"
    );
    assert_eq!(starts(&ix, &top).len(), 3, "declaration and two calls");
    // Locals of the generic body are indexed once, not per instantiation.
    let n = key_at(&ix, src, "n = s", 0);
    assert_eq!(n.kind, SymbolKind::Local);
    assert_eq!(starts(&ix, &n).len(), 2);
}
