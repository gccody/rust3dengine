//! The complete example from `docs/spark/abi.md`, kept compiling and passing
//! so the documentation cannot drift from the implementation.

use spark::{HostRegistry, Instance, Type, Value, Vm, compile};
use std::rc::Rc;

struct Ctx {
    positions: Vec<glam::Vec3>,
    log: Vec<String>,
}

fn index(v: &Value) -> usize {
    usize::try_from(v.as_entity().unwrap_or(0)).unwrap_or(0)
}

#[test]
fn abi_document_example() -> Result<(), Box<dyn std::error::Error>> {
    let mut reg: HostRegistry<Ctx> = HostRegistry::new();
    reg.function(
        "game",
        "log",
        &[Type::Str],
        Type::Unit,
        |ctx: &mut Ctx, args| {
            ctx.log.push(args[0].to_string());
            Ok(Value::Unit)
        },
    )?;
    reg.property(
        Type::Entity,
        "position",
        Type::Vec3,
        |ctx: &mut Ctx, args| Ok(Value::Vec3(ctx.positions[index(&args[0])])),
        |ctx: &mut Ctx, args| {
            let i = index(&args[0]);
            ctx.positions[i] = args[1].as_vec3().ok_or("expected vec3")?;
            Ok(Value::Unit)
        },
    )?;
    reg.method(
        Type::Entity,
        "jump",
        &[Type::Float],
        Type::Unit,
        |ctx: &mut Ctx, args| {
            let i = index(&args[0]);
            #[allow(clippy::cast_possible_truncation)]
            let dy = args[1].as_float().unwrap_or(0.0) as f32;
            ctx.positions[i].y += dy;
            Ok(Value::Unit)
        },
    )?;
    let hooks = reg.register_standard_hooks()?;

    let source = r#"
export var speed = 2.0
fn on_update(dt: float) {
    self.position.x += speed * dt
    if self.position.x > 1.0 { self.jump(0.5) }
    game.log("x = " + str(self.position.x))
}
"#;
    let module = Rc::new(
        compile(source, "mover.spark", &reg)
            .map_err(|d| spark::render_all(&d, source, "mover.spark"))?,
    );

    let mut vm = Vm::new();
    let mut ctx = Ctx {
        positions: vec![glam::Vec3::ZERO; 2],
        log: vec![],
    };
    let mut inst = Instance::new(Rc::clone(&module), 1);
    inst.init_globals(&mut vm, &mut ctx)?;
    inst.set_export("speed", Value::Float(4.0))?;
    if inst.has_hook_id(hooks.on_update) {
        inst.call_hook_id(&mut vm, hooks.on_update, &[Value::Float(0.5)], &mut ctx)?;
    }
    assert_eq!(ctx.positions[1], glam::Vec3::new(2.0, 0.5, 0.0));
    assert_eq!(ctx.log, vec!["x = 2.0".to_string()]);
    Ok(())
}
