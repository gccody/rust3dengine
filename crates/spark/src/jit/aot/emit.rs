//! Bytecode to C: the ahead-of-time backend's code generator.
//!
//! # Why it mirrors the JIT translator
//!
//! The C a release build ships runs under exactly the contract the JIT's
//! machine code does (`docs/spark/jit.md`): the interpreter stays the
//! reference, every rare or failing case leaves through a side exit that
//! turns native frames back into interpreter frames, the instruction
//! budget is charged per fuel segment, and heap values are only touched by
//! the same safe Rust helpers. So this generator consumes the JIT's own
//! [`Analysis`] (blocks, liveness, location states, fuel segments, entry
//! points, container speculation) and reproduces the translator's register
//! discipline (`translate.rs`): plain values live in C locals, one per
//! register and class, and are written back to the register file only
//! where something else may read it (helpers, calls, side exits).
//!
//! It also keeps the translator's two optimizations a C compiler cannot
//! do on its own, because they rest on facts about the runtime the C does
//! not show:
//!
//! * **Guard facts.** A checked array header, struct element or field
//!   class stays proven in C locals until something may invalidate it
//!   (the JIT's own `analysis::fact_kills` rules, or a new value in a
//!   register it depends on). The C compiler cannot common up these
//!   checks itself: every store through a register-file pointer may alias
//!   them.
//! * **Two copies of the function.** Blocks are emitted in the location
//!   states *with* the loop-header preference (`Analysis::entry`), where
//!   dead registers a loop writes plain values to are known to hold no
//!   heap value, so their definitions need no drop check. An edge that
//!   cannot prove that (a stale heap value from before the loop)
//!   continues in a second copy emitted in the states without the
//!   preference (`Analysis::entry_plain`), as the translator's plain loop
//!   copy does, instead of leaving to the interpreter.
//!
//! What it leaves out are the translator's Cranelift-specific details
//! (hoisted loop pre-headers, cold-block parameter passing, shared exit
//! stubs): the C compiler does the equivalent work (loop-invariant code,
//! register allocation, inlining between the functions of one library,
//! which the JIT cannot do at all).

use super::super::analysis::{self, Ab, Analysis, Class, Plan, Use};
use super::super::ctx::{
    self, OFF_CRITICAL, OFF_EXIT_BASE, OFF_EXIT_FUEL, OFF_EXIT_FUNC, OFF_EXIT_KIND, OFF_EXIT_PC,
    OFF_EXIT_SOFT, OFF_GLOBALS, OFF_PANICKED, OFF_RET, OFF_SCRATCH, OFF_SELF, OFF_STACK_FLOOR,
    PAYLOAD, SLOT, TAG_ARRAY, TAG_BOOL, TAG_ENTITY, TAG_ENUM, TAG_FIRST_HEAP, TAG_FLOAT, TAG_INT,
    TAG_QUAT, TAG_STRUCT, TAG_UNIT, TAG_VEC2, TAG_VEC3,
};
use super::super::layout::Layout;
use super::{H, MATH1, MATH2};
use crate::builtins::Builtin;
use crate::bytecode::{Function, Instr, Module, Reg};
use crate::value::Value;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

/// Most dirty registers a side exit writes back (as the translator's
/// `MAX_DIRTY`): past it, registers are written back in the hot path, so
/// code size stays linear in the function's length.
const MAX_DIRTY: usize = 16;

/// Most bytes of plain-value locals one C function may have (see
/// [`FnEmit::build`]): about the JIT's `MAX_FRAME` once the C compiler's
/// temporaries are added.
const MAX_LOCAL_BYTES: usize = 16 << 10;

/// Functions with more bytes of locals than this are never inlined into
/// their callers, so inlining cannot pile frames up.
const INLINE_LOCAL_BYTES: usize = 2 << 10;

/// Bytecode instructions of a function the C compiler is asked to inline
/// (`inline`; it still decides).
const INLINE_CODE: usize = 64;

/// Instructions, callees included, of a straight function that is always
/// inlined (`SPK_FORCE_INLINE`). Bounds the code forced inlining makes:
/// without it, nested branches could multiply it.
const INLINE_FLAT: usize = 128;

/// Heap slots a return releases one by one, inline (more: one test, then
/// the helper for the whole frame).
const INLINE_RELEASE: usize = 8;

/// Registers the native entry drops early at most (each costs a tag load
/// per call).
const MAX_ENTRY_DROPS: usize = 24;

/// Bytes of a local of class `k`.
fn local_size(k: Class) -> usize {
    match k {
        Class::Bool => 1,
        Class::Int | Class::Entity | Class::Float | Class::Vec2 => 8,
        Class::Vec3 => 12,
        Class::Quat => 16,
    }
}

type R<T> = Result<T, String>;

/// The C type of a class's local variables.
fn ctype(k: Class) -> &'static str {
    match k {
        Class::Bool => "uint8_t",
        Class::Int | Class::Entity => "int64_t",
        Class::Float => "double",
        Class::Vec2 => "spk_v2",
        Class::Vec3 => "spk_v3",
        Class::Quat => "spk_q",
    }
}

/// The suffix of a class in local names and macros.
fn csuf(k: Class) -> &'static str {
    match k {
        Class::Bool => "b",
        Class::Int => "i",
        Class::Entity => "e",
        Class::Float => "f",
        Class::Vec2 => "v2",
        Class::Vec3 => "v3",
        Class::Quat => "q",
    }
}

/// The union member of a slot's payload holding a class.
fn member(k: Class) -> &'static str {
    match k {
        Class::Bool => "b",
        Class::Int | Class::Entity => "i",
        Class::Float => "f",
        Class::Vec2 => "v2",
        Class::Vec3 => "v3",
        Class::Quat => "q",
    }
}

fn class_tag(k: Class) -> u8 {
    match k {
        Class::Bool => TAG_BOOL,
        Class::Int => TAG_INT,
        Class::Float => TAG_FLOAT,
        Class::Vec2 => TAG_VEC2,
        Class::Vec3 => TAG_VEC3,
        Class::Quat => TAG_QUAT,
        Class::Entity => TAG_ENTITY,
    }
}

/// Bytes of an unboxed array element of class `k`.
fn raw_size(k: Class) -> i64 {
    match k {
        Class::Bool => 1,
        Class::Int | Class::Float | Class::Entity | Class::Vec2 => 8,
        Class::Vec3 => 12,
        Class::Quat => 16,
    }
}

/// The `ArrayKind` discriminant of arrays storing class `k` unboxed.
fn raw_kind(k: Class) -> u8 {
    class_tag(k)
}

/// The `ArrayKind` discriminant of arrays of boxed values.
const KIND_VALUES: u8 = 0;

/// The return type of the internal function of `f`.
fn ret_type(f: &Function) -> String {
    match Class::of(&f.ret) {
        Some(k) => format!("spk_r{}", csuf(k)),
        None => "int64_t".to_string(),
    }
}

/// Whether the internal function of `f` takes a result slot.
fn has_retp(f: &Function) -> bool {
    Class::of(&f.ret).is_none()
}

/// An exact C expression for an `f64`.
pub(super) fn f64_lit(x: f64) -> String {
    format!("spk_f64(0x{:016x}ull)", x.to_bits())
}

/// An exact C expression for an `f32`.
pub(super) fn f32_lit(x: f32) -> String {
    format!("spk_f32(0x{:08x}u)", x.to_bits())
}

/// An `i64` C literal (the most negative value has no literal).
pub(super) fn i64_lit(x: i64) -> String {
    if x == i64::MIN {
        "INT64_MIN".to_string()
    } else {
        format!("INT64_C({x})")
    }
}

/// The C prelude every generated library starts with: the value and
/// context layouts as this build has them, the helper table, and small
/// inline functions.
pub(super) fn prelude(lay: Option<&Layout>) -> String {
    let mut s = String::new();
    s.push_str(include_str!("prelude.h"));
    let _ = writeln!(s, "#define SPK_SLOT {SLOT}");
    let _ = writeln!(s, "#define SPK_PAYLOAD {PAYLOAD}");
    for (name, off) in [
        ("GLOBALS", OFF_GLOBALS),
        ("SELF", OFF_SELF),
        ("EXIT_PC", OFF_EXIT_PC),
        ("EXIT_KIND", OFF_EXIT_KIND),
        ("EXIT_BASE", OFF_EXIT_BASE),
        ("EXIT_FUEL", OFF_EXIT_FUEL),
        ("EXIT_FUNC", OFF_EXIT_FUNC),
        ("CRITICAL", OFF_CRITICAL),
        ("EXIT_SOFT", OFF_EXIT_SOFT),
        ("PANICKED", OFF_PANICKED),
        ("STACK_FLOOR", OFF_STACK_FLOOR),
        ("SCRATCH", OFF_SCRATCH),
        ("RET", OFF_RET),
        ("HELPERS", ctx::OFF_AOT_HELPERS),
        ("METER", ctx::OFF_METER),
    ] {
        let _ = writeln!(s, "#define SPK_OFF_{name} {off}");
    }
    let _ = writeln!(s, "#define SPK_EXIT_DEOPT {}", ctx::EXIT_DEOPT);
    let _ = writeln!(s, "#define SPK_EXIT_FAULT {}", ctx::EXIT_FAULT);
    let _ = writeln!(s, "#define SPK_SOFT_LIMIT {}", ctx::SOFT_LIMIT);
    let _ = writeln!(s, "#define SPK_SOFT_NO_CODE {}", ctx::SOFT_NO_CODE);
    let _ = writeln!(
        s,
        "#define SPK_LOG_FRAME_UNIT {}",
        super::super::stack::LOG_FRAME_UNIT
    );
    if let Some(l) = lay {
        for (name, v) in [
            ("ARR_FLAG", l.arr_flag),
            ("ARR_TAG", l.arr_tag),
            ("ARR_DATA", l.arr_data),
            ("ARR_LEN", l.arr_len),
            ("ARR_CAP", l.arr_cap),
            ("ARR_STRONG", l.arr_strong),
            ("FAT_ADDR", l.fat_addr),
            ("FAT_LEN", l.fat_len),
            ("ST_STRONG", l.st_strong),
            ("ST_WEAK", l.st_weak),
            ("ST_FIELDS", l.st_fields),
            ("EN_PAYLOAD", l.en_payload),
            ("EN_TAG", l.en_tag),
        ] {
            let _ = writeln!(s, "#define SPK_L_{name} {v}");
        }
        let _ = writeln!(
            s,
            "#define SPK_L_UNIQUE_STRONG {}",
            i64_lit(l.unique_strong)
        );
        let _ = writeln!(s, "#define SPK_L_UNIQUE_WEAK {}", i64_lit(l.unique_weak));
        let _ = writeln!(s, "#define SPK_M_HEAP {}", ctx::METER_HEAP);
        let _ = writeln!(
            s,
            "#define SPK_MAX_ARRAY_LEN {}u",
            crate::builtins::MAX_ARRAY_LEN
        );
    }
    let _ = writeln!(s, "#define SPK_TAG_FIRST_HEAP {TAG_FIRST_HEAP}");
    let _ = writeln!(s, "#define SPK_H_DROP {}", H::DropSlot as usize);
    s.push_str(include_str!("prelude_ctx.h"));
    s
}

/// Translator state of one register (as `translate::Rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rs {
    /// Cached in the C local of this class.
    k: Option<Class>,
    /// The cached value differs from memory.
    dirty: bool,
    /// Memory may hold a heap value.
    heap: bool,
}

const MEM: Rs = Rs {
    k: None,
    dirty: false,
    heap: true,
};

struct St<'a>(&'a [Rs]);
impl analysis::Locs for St<'_> {
    fn reg_class(&self, r: Reg) -> Option<Class> {
        self.0.get(usize::from(r)).and_then(|s| s.k)
    }
}

/// Where a guard failure goes.
#[derive(Clone, Debug)]
enum Fail {
    /// Leave before the instruction at this pc.
    Exit(usize),
    /// Jump to this slow-path label.
    Slow(String),
}

/// Where an array operand is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrSrc {
    /// A register.
    Reg(usize),
    /// A global.
    Global(u16),
}

/// The array a fact is about: a register at one definition (its
/// generation, see `FnEmit::gens`) or a global.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrKey {
    Reg(usize, u32),
    Global(u16),
}

/// The struct a fact is about: element `idx` (a register at one
/// definition) of an array, or the struct in a register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ElemKey {
    Index(ArrKey, usize, u32),
    Reg(usize, u32),
}

/// The array is a `kind` array that is not exclusively borrowed (`write`:
/// not borrowed at all); C locals `f<id>_in`, `f<id>_data` and `f<id>_len`
/// hold its header, element storage and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ArrFact {
    key: ArrKey,
    kind: u8,
    write: bool,
    id: usize,
    src: ArrSrc,
}

/// The value is a struct (`enums`: or an enum value) with at least
/// `proven` fields (`unique`: referenced only here); C locals `f<id>_slot`,
/// `f<id>_addr`, `f<id>_nf` and `f<id>_items` hold its slot, heap object,
/// field count and first field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ElemFact {
    key: ElemKey,
    id: usize,
    proven: usize,
    unique: bool,
    enums: bool,
}

/// Field `field` of the struct holds a plain value of class `k`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FieldFact {
    key: ElemKey,
    field: usize,
    k: Class,
}

/// Register `idx` (generation `idx_gen`) holds an index below the length
/// of the array that array fact `arr` is about: a loop pre-header checked
/// it for every value the counter of a counted loop takes (see "Loop
/// versions" in `docs/spark/jit.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RangeFact {
    arr: ArrKey,
    idx: usize,
    idx_gen: u32,
}

/// Guard results valid at the current point of the C code: the checked
/// pointers live in function-scope C locals, so a fact holds wherever every
/// path to it proved it (as the translator's `Facts`; see "Guard facts" in
/// `docs/spark/jit.md`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Facts {
    arrs: Vec<ArrFact>,
    elems: Vec<ElemFact>,
    fields: Vec<FieldFact>,
    ranges: Vec<RangeFact>,
    /// No write-back sequence is open (`ctx.critical` is 0): inline
    /// stores need not check it.
    no_critical: bool,
    /// Per register (empty: none): its slot holds no heap value, so a
    /// definition needs no drop check. Taken from the register states at
    /// each edge (`Rs::heap`) and given back to them at the block's entry.
    clean: Vec<bool>,
}

impl Facts {
    /// Keeps the facts that `o` has too.
    fn meet(&mut self, o: &Self) {
        self.arrs.retain(|f| o.arrs.contains(f));
        self.elems.retain(|f| o.elems.contains(f));
        self.fields.retain(|f| o.fields.contains(f));
        self.ranges.retain(|f| o.ranges.contains(f));
        self.no_critical &= o.no_critical;
        if self.clean.len() == o.clean.len() {
            for (a, b) in self.clean.iter_mut().zip(&o.clean) {
                *a &= *b;
            }
        } else {
            self.clean.clear();
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// An array a loop's pre-header proves once (`analysis::HoistArr`), into
/// the C locals of fact `id` that the loop's facts then name; `ranged`:
/// the pre-header also checked every value of the loop's counter against
/// its length.
#[derive(Clone, Copy, Debug)]
struct Hoist {
    src: ArrSrc,
    kind: u8,
    write: bool,
    id: usize,
    ranged: bool,
}

/// A loop compiled with a pre-header (`analysis::LoopPlan`): the edges
/// from outside into `entry` check the hoisted guards once, and the main
/// copy of the loop's blocks `header..=last` runs with their facts; a
/// failed check, or an edge inside the loop that lost one of them,
/// continues in the plain copy (see "Loop versions" in
/// `docs/spark/aot.md`).
#[derive(Clone, Debug)]
struct LoopC {
    header: usize,
    entry: usize,
    last: usize,
    arrs: Vec<Hoist>,
    /// The counter register of a counted loop (and whether it has a
    /// step), if its registers are cached ints at the header.
    counter: Option<(usize, bool)>,
    /// The pre-header checks that no write-back sequence is open; nothing
    /// in the loop opens one.
    no_critical: bool,
}

/// Which functions of a module the library has code for, and their C
/// names (see [`super::Gen`]).
pub(super) struct Names<'a> {
    /// Symbol prefix of the module (`s<index>`).
    pub prefix: &'a str,
    /// Per function: whether the library has C for it.
    pub compiled: &'a [bool],
    /// Per function: calls to it leave no new heap value behind
    /// (`analysis::heap_free_calls`).
    pub heap_free: &'a [bool],
    /// Per function: its instructions with straight callees inlined, 0
    /// if not straight (`analysis::Callees::flat`).
    pub flat: &'a [u32],
    /// Per function: the library also has its clean-entry variant
    /// (`<name>c`), for native calls whose register window holds no heap
    /// value but in the heap parameters. Such a call skips the drops of
    /// stale values the function would check for at entry and before its
    /// writes. The caller knows its own registers; the slots above its
    /// frame never hold a heap value while it runs (a frame that may hold
    /// one releases it when it returns, `Function::clear_on_return`, and
    /// a fault clears the whole register stack), see `docs/spark/aot.md`.
    pub clean: &'a [bool],
}

/// Passes [`emit_function`] makes at most.
const MAX_PASSES: usize = 4;

/// The C of function `fidx`. An entry point or loop header assumes the
/// clean registers (`Facts::clean`) the edges emitted before it bring; an
/// edge emitted after it that does not bring one continues in the plain
/// copy. Such a register is then left out of what that block assumes and
/// the function emitted again, until every edge keeps what its target
/// assumes (or the passes run out: the code is correct either way).
pub(super) fn emit_function<C>(
    module: &Module<C>,
    fidx: usize,
    an: &Analysis,
    lay: Option<&Layout>,
    names: &Names<'_>,
    clean_entry: bool,
) -> R<String> {
    let mut mask: Option<Vec<Vec<bool>>> = None;
    let mut pass = 0;
    loop {
        let mut e = FnEmit::new(module, fidx, an, lay, names)?;
        e.clean_entry = clean_entry;
        if let Some(m) = &mask {
            e.mask.clone_from(m);
        }
        let (code, lost) = e.build()?;
        pass += 1;
        if pass == MAX_PASSES || !lost.iter().flatten().any(|&b| b) {
            return Ok(code);
        }
        let m = mask.get_or_insert_with(|| vec![vec![true; an.nregs]; an.blocks.len()]);
        for (mb, lb) in m.iter_mut().zip(&lost) {
            for (x, &l) in mb.iter_mut().zip(lb) {
                *x &= !l;
            }
        }
    }
}

/// Emits the C of one function.
pub(super) struct FnEmit<'a, C> {
    module: &'a Module<C>,
    f: &'a Function,
    fidx: usize,
    an: &'a Analysis,
    lay: Option<&'a Layout>,
    names: &'a Names<'a>,
    /// Block entry states of the main copy (`Analysis::entry`).
    entry: &'a [Vec<Ab>],
    /// Block entry states of the plain copy (`Analysis::entry_plain`),
    /// if a loop preferred plain states (see the module docs).
    plain: Option<&'a [Vec<Ab>]>,
    /// Emitting the plain copy (labels `P<block>`).
    copy: bool,
    /// Per block: the plain copy has an edge into it.
    want_p: Vec<bool>,
    out: String,
    st: Vec<Rs>,
    /// The C locals used: (register, class suffix) to class.
    vars: BTreeMap<(usize, &'static str), Class>,
    /// Fuel to report on side exits instead of the segment arithmetic.
    raw_fuel: Option<String>,
    dead: bool,
    pc: usize,
    /// Per copy and block: registers from here on enter it clean.
    dirty_cut: [Vec<usize>; 2],
    ret: Option<Class>,
    fail_ret: String,
    labels: usize,
    /// Guard facts valid at the current point.
    facts: Facts,
    /// Per register: bumped at every definition, so that facts keyed on
    /// an older value no longer match.
    gens: Vec<u32>,
    /// Per (copy, block): the meet of the facts on the forward edges into
    /// it emitted so far.
    incoming: HashMap<(bool, usize), Facts>,
    /// Declarations of the facts' C locals.
    fact_decls: Vec<String>,
    /// Facts created so far (their C locals' ids).
    fact_ids: usize,
    /// The loops with pre-headers.
    loops: Vec<LoopC>,
    /// Per block: the loops (in `loops`) whose hoisted facts the main
    /// copy assumes at its entry (loop headers inside them only).
    claims: Vec<Vec<usize>>,
    /// The block being emitted (`None` in the entry stubs).
    cur: Option<usize>,
    /// Emitting the interpreter entry stubs.
    in_dispatch: bool,
    /// Per block: the registers whose cleanness (`Facts::clean`) its
    /// entry may assume, if it is a loop header or an entry point (see
    /// [`emit_function`]).
    mask: Vec<Vec<bool>>,
    /// Per entry point and loop header of the main copy, once emitted: the
    /// registers it assumes clean; every later edge into it must bring
    /// them, else it continues in the plain copy.
    clean_claim: Vec<Option<Vec<bool>>>,
    /// Per block: claimed clean registers a later edge (not an entry stub)
    /// did not bring.
    lost: Vec<Vec<bool>>,
    /// The clean-entry variant (`<name>c`, see [`Names::clean`]): entered
    /// only by native calls whose callers proved every register slot of
    /// the frame free of heap values, except heap parameters; no
    /// interpreter entries.
    clean_entry: bool,
}

impl<'a, C> FnEmit<'a, C> {
    pub(super) fn new(
        module: &'a Module<C>,
        fidx: usize,
        an: &'a Analysis,
        lay: Option<&'a Layout>,
        names: &'a Names<'a>,
    ) -> R<Self> {
        let f = module.functions.get(fidx).ok_or("no such function")?;
        let plain = (!an.entry_plain.is_empty()).then_some(an.entry_plain.as_slice());
        let cut = |states: &[Vec<Ab>]| -> Vec<usize> {
            an.blocks
                .iter()
                .enumerate()
                .map(|(bi, blk)| {
                    let mut n = 0;
                    for (r, st) in states[bi].iter().enumerate().take(an.nregs) {
                        if matches!(st, Ab::Reg(_)) && an.live(blk.start, r) {
                            n += 1;
                            if n == MAX_DIRTY {
                                return r + 1;
                            }
                        }
                    }
                    an.nregs
                })
                .collect()
        };
        let dirty_cut = [cut(&an.entry), cut(plain.unwrap_or(&an.entry))];
        let ret = Class::of(&f.ret);
        let fail_ret = match ret {
            Some(k) => format!("(spk_r{}){{-1}}", csuf(k)),
            None => "-1".to_string(),
        };
        Ok(Self {
            module,
            f,
            fidx,
            an,
            lay,
            names,
            entry: &an.entry,
            plain,
            copy: false,
            want_p: vec![false; an.blocks.len()],
            out: String::new(),
            st: vec![MEM; an.nregs],
            vars: BTreeMap::new(),
            raw_fuel: None,
            dead: false,
            pc: 0,
            dirty_cut,
            ret,
            fail_ret,
            labels: 0,
            facts: Facts::default(),
            gens: vec![0; an.nregs],
            incoming: HashMap::new(),
            fact_decls: Vec::new(),
            fact_ids: 0,
            loops: Vec::new(),
            claims: vec![Vec::new(); an.blocks.len()],
            cur: None,
            in_dispatch: false,
            mask: vec![vec![true; an.nregs]; an.blocks.len()],
            clean_claim: vec![None; an.blocks.len()],
            lost: vec![vec![false; an.nregs]; an.blocks.len()],
            clean_entry: false,
        })
    }

    /// The C prototype (without `;` or body) of the internal function.
    pub(super) fn prototype(prefix: &str, fidx: usize, f: &Function) -> String {
        Self::prototype_of(prefix, fidx, f, false)
    }

    /// [`Self::prototype`] of the function or of its clean-entry variant.
    pub(super) fn prototype_of(prefix: &str, fidx: usize, f: &Function, clean: bool) -> String {
        let c = if clean { "c" } else { "" };
        let mut s = format!(
            "static {} {prefix}_{fidx}{c}(char* ctx, SV* base, int64_t fuel, int64_t depth, int64_t entry",
            ret_type(f)
        );
        if has_retp(f) {
            s.push_str(", SV* retp");
        }
        for (i, ty) in f.params.iter().enumerate() {
            if let Some(k) = Class::of(ty) {
                let _ = write!(s, ", {} p{i}", ctype(k));
            }
        }
        s.push(')');
        s
    }

    /// A clean-entry variant that just calls the function (when the
    /// variant itself cannot be generated).
    pub(super) fn clean_wrapper(prefix: &str, fidx: usize, f: &Function) -> String {
        let mut args = String::from("ctx, base, fuel, depth, entry");
        if has_retp(f) {
            args.push_str(", retp");
        }
        for (i, ty) in f.params.iter().enumerate() {
            if Class::of(ty).is_some() {
                let _ = write!(args, ", p{i}");
            }
        }
        format!(
            "{} {{ return {prefix}_{fidx}({args}); }}\n",
            Self::prototype_of(prefix, fidx, f, true)
        )
    }

    /// The host-entry wrapper of function `fidx` (the platform's C
    /// convention: `(ctx, base, fuel, depth, entry) -> fuel`).
    pub(super) fn host_entry(prefix: &str, fidx: usize, f: &Function) -> String {
        let mut s = format!(
            "static int64_t {prefix}_e{fidx}(char* ctx, SV* base, int64_t fuel, int64_t depth, int64_t entry) {{\n"
        );
        let mut args = String::from("ctx, base, fuel, depth, entry");
        if has_retp(f) {
            args.push_str(", (SV*)(ctx + SPK_OFF_RET)");
        }
        for ty in &f.params {
            if let Some(k) = Class::of(ty) {
                let _ = write!(args, ", spk_zero_{}()", csuf(k));
            }
        }
        match Class::of(&f.ret) {
            Some(k) => {
                let _ = writeln!(s, "  spk_r{} r = {prefix}_{fidx}({args});", csuf(k));
                let _ = writeln!(
                    s,
                    "  spk_st_{}((SV*)(ctx + SPK_OFF_RET), r.v);\n  return r.fuel;",
                    csuf(k)
                );
            }
            None => {
                let _ = writeln!(s, "  return {prefix}_{fidx}({args});");
            }
        }
        s.push_str("}\n");
        s
    }

    fn label(&mut self, what: &str) -> String {
        self.labels += 1;
        format!("{what}{}", self.labels)
    }

    fn var(&mut self, r: usize, k: Class) -> String {
        self.vars.insert((r, csuf(k)), k);
        format!("r{r}{}", csuf(k))
    }

    fn slot(r: usize) -> String {
        format!("(base + {r})")
    }

    fn emit(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }

    // ---- register state ----

    fn set(&mut self, r: usize, s: Rs) {
        if let Some(x) = self.st.get_mut(r) {
            *x = s;
        }
    }

    /// Stores cached register `r` to memory (without changing the state).
    fn store_code(&mut self, r: usize) -> String {
        match self.st[r].k {
            Some(k) => {
                let v = self.var(r, k);
                format!("spk_st_{}({}, {v});", csuf(k), Self::slot(r))
            }
            None => String::new(),
        }
    }

    fn flush(&mut self, r: usize) {
        if self.st[r].k.is_some() && self.st[r].dirty {
            let c = self.store_code(r);
            self.emit(&c);
            self.st[r].dirty = false;
        }
    }

    /// The live dirty registers before `pc` (what a side exit writes back).
    fn exit_regs(&self, pc: usize) -> Vec<usize> {
        (0..self.an.nregs)
            .filter(|&r| self.st[r].k.is_some() && self.st[r].dirty && self.an.live(pc, r))
            .collect()
    }

    /// Bounds what a side exit before `pc` writes back.
    fn limit_dirty(&mut self, pc: usize) {
        let regs = self.exit_regs(pc);
        for &r in regs.iter().skip(MAX_DIRTY) {
            self.flush(r);
        }
    }

    /// The fuel a side exit before `pc` reports.
    fn exit_fuel(&self, pc: usize) -> String {
        match &self.raw_fuel {
            Some(v) => v.clone(),
            None => {
                let extra = i64::from(self.an.charged_after.get(pc).copied().unwrap_or(0));
                format!("(fuel + {extra})")
            }
        }
    }

    /// The code of a side exit before `pc` (`why`: a soft reason).
    fn exit_code(&mut self, pc: usize, why: Option<u8>) -> String {
        self.limit_dirty(pc);
        let mut s = String::from("{ ");
        for r in self.exit_regs(pc) {
            let c = self.store_code(r);
            s.push_str(&c);
            s.push(' ');
        }
        if let Some(w) = why {
            let _ = write!(s, "SPK_CTX8(ctx, SPK_OFF_EXIT_SOFT) = {w}; ");
        }
        let fuel = self.exit_fuel(pc);
        let _ = write!(
            s,
            "spk_exit(ctx, base, {pc}u, {fuel}, {}u, SPK_EXIT_DEOPT); return {}; }}",
            self.fidx, self.fail_ret
        );
        s
    }

    /// Leaves before `pc` if `cond` holds.
    fn guard(&mut self, cond: &str, pc: usize) {
        let x = self.exit_code(pc, None);
        self.emit(&format!("if (SPK_UNLIKELY({cond})) {x}"));
    }

    /// Soft exit before `pc` if `cond` holds.
    fn guard_soft(&mut self, cond: &str, pc: usize, why: u8) {
        let x = self.exit_code(pc, Some(why));
        self.emit(&format!("if (SPK_UNLIKELY({cond})) {x}"));
    }

    /// A guard: exit or slow path.
    fn check(&mut self, cond: &str, on: &Fail) {
        match on {
            Fail::Exit(pc) => self.guard(cond, *pc),
            Fail::Slow(l) => self.emit(&format!("if (SPK_UNLIKELY({cond})) goto {l};")),
        }
    }

    /// Always leaves before `pc`; the rest of the block is unreachable.
    fn force_deopt(&mut self, pc: usize) {
        let x = self.exit_code(pc, None);
        self.emit(&x);
        self.dead = true;
    }

    /// The plain value of register `r` as class `k` (a C local), loading
    /// and tag-checking it if needed; `None` if cached as another class.
    fn get(&mut self, r: usize, k: Class) -> Option<String> {
        match self.st[r].k {
            Some(c) if c == k => Some(self.var(r, k)),
            Some(_) => None,
            None => {
                let pc = self.pc;
                self.guard(&format!("base[{r}].tag != {}", class_tag(k)), pc);
                let v = self.var(r, k);
                self.emit(&format!("{v} = base[{r}].u.{};", member(k)));
                self.set(
                    r,
                    Rs {
                        k: Some(k),
                        dirty: false,
                        heap: false,
                    },
                );
                Some(v)
            }
        }
    }

    /// Drops a heap value in slot expression `slot` if there is one: an
    /// array or struct someone else still references only loses this
    /// reference, inline (`Rc::drop` with a strong count above its unique
    /// value frees nothing; the slot is left `unit`, as the helper leaves
    /// it); anything else drops through the helper.
    fn drop_check(&mut self, slot: &str) {
        let f = self.fail_ret.clone();
        let drop = H::DropSlot as usize;
        if self.lay.is_some() {
            self.emit(&format!(
                "if (SPK_UNLIKELY(({slot})->tag >= {TAG_FIRST_HEAP})) {{ SV* d_ = {slot}; char* p_ = d_->tag == {TAG_ARRAY} ? (char*)d_->u.p : d_->tag == {TAG_STRUCT} ? SPK_LDP(d_, SPK_L_FAT_ADDR) : 0; int32_t c_off_ = d_->tag == {TAG_ARRAY} ? SPK_L_ARR_STRONG : SPK_L_ST_STRONG; uint64_t c_; if (SPK_LIKELY(p_ != 0) && (c_ = SPK_LDU64(p_, c_off_)) > (uint64_t)SPK_L_UNIQUE_STRONG) {{ SPK_STU64(p_, c_off_, c_ - 1); d_->tag = {TAG_UNIT}; }} else if (SPK_H(ctx, {drop}, spk_h_drop)(ctx, d_) < 0) return {f}; }}"
            ));
            return;
        }
        self.emit(&format!(
            "if (SPK_UNLIKELY(({slot})->tag >= {TAG_FIRST_HEAP})) {{ if (SPK_H(ctx, {drop}, spk_h_drop)(ctx, {slot}) < 0) return {f}; }}"
        ));
    }

    /// Register `r` gets a new value: facts keyed on its old one end.
    fn bump(&mut self, r: usize) {
        let Some(g) = self.gens.get_mut(r) else {
            return;
        };
        *g = g.wrapping_add(1);
        let now = *g;
        let stale = |k: &ArrKey| matches!(*k, ArrKey::Reg(x, gn) if x == r && gn != now);
        let stale_e = |k: &ElemKey| match *k {
            ElemKey::Index(a, i, gi) => stale(&a) || (i == r && gi != now),
            ElemKey::Reg(x, gn) => x == r && gn != now,
        };
        self.facts.arrs.retain(|f| !stale(&f.key));
        self.facts.elems.retain(|f| !stale_e(&f.key));
        self.facts.fields.retain(|f| !stale_e(&f.key));
        self.facts
            .ranges
            .retain(|f| !stale(&f.arr) && !(f.idx == r && f.idx_gen != now));
    }

    /// Defines register `r` as a plain value: `expr` (of class `k`).
    fn def(&mut self, r: usize, k: Class, expr: &str) {
        let v = self.var(r, k);
        if self.st[r].heap {
            // The value is computed first, as the translator does.
            let t = format!("{} t_ = {expr};", ctype(k));
            self.emit(&format!("{{ {t}"));
            self.drop_check(&Self::slot(r));
            self.emit(&format!("{v} = t_; }}"));
        } else {
            self.emit(&format!("{v} = {expr};"));
        }
        // After the value is computed: `expr` may read facts about the
        // old value.
        self.bump(r);
        self.set(
            r,
            Rs {
                k: Some(k),
                dirty: true,
                heap: false,
            },
        );
    }

    fn def_mem(&mut self, r: usize) {
        self.bump(r);
        self.set(r, MEM);
    }

    /// Leaves before `pc` (softly) if one of the dead registers `regs`
    /// holds a heap value.
    fn require_clean(&mut self, regs: &[usize], pc: usize) {
        if regs.is_empty() {
            return;
        }
        let tags: Vec<String> = regs.iter().map(|r| format!("base[{r}].tag")).collect();
        let cond = format!("(({}) & {TAG_FIRST_HEAP})", tags.join(" | "));
        self.guard_soft(&cond, pc, ctx::SOFT_LIMIT);
    }

    // ---- control flow ----

    /// The block entry states of the main or the plain copy.
    fn states(&self, copy: bool) -> &'a [Vec<Ab>] {
        match (copy, self.plain) {
            (true, Some(p)) => p,
            _ => self.entry,
        }
    }

    fn must_be_clean(&self, copy: bool, bi: usize, r: usize) -> bool {
        r >= self.dirty_cut[usize::from(copy)][bi]
    }

    /// Emits the reconciliation for the edge to `target_pc` and the jump
    /// (within the copy being emitted). Leaves the state unchanged.
    fn reconcile_and_jump(&mut self, target_pc: usize) -> R<()> {
        self.reconcile_into(target_pc, self.copy)
    }

    /// Emits the reconciliation for the edge to `target_pc` in copy `copy`
    /// and the jump. Leaves the state unchanged.
    fn reconcile_into(&mut self, target_pc: usize, copy: bool) -> R<()> {
        let bi = self.an.block_of[target_pc];
        let start = self.an.blocks[bi].start;
        // Main copy: an edge from outside into a loop with a pre-header
        // runs it; an edge into a loop header must bring the hoisted facts
        // the header assumes, else it continues in the plain copy.
        let mut pre = None;
        if !copy {
            let cur = self.cur;
            pre = self
                .loops
                .iter()
                .position(|lp| lp.entry == bi && cur.is_none_or(|s| s < lp.header || s > lp.last));
            // The registers clean after this edge's reconciliation: cached
            // or plain in the target's state, else as they are now.
            let missing: Vec<usize> = match &self.clean_claim[bi] {
                Some(claim) => (0..self.an.nregs)
                    .filter(|&r| {
                        claim[r]
                            && matches!(self.entry[bi][r], Ab::Mem | Ab::Unset)
                            && self.st[r].heap
                    })
                    .collect(),
                None => Vec::new(),
            };
            if !missing.is_empty() {
                if !self.in_dispatch {
                    for &r in &missing {
                        self.lost[bi][r] = true;
                    }
                }
                return self.reconcile_into(target_pc, true);
            }
            if !self.claims[bi].is_empty() {
                let mut after = self.facts.clone();
                if let Some(l) = pre {
                    self.loop_facts(l, &mut after);
                }
                // A counted loop's back edge: `ForLoop` keeps its counter
                // below the end the pre-header checked.
                let exempt = match self.f.code.get(self.pc) {
                    Some(
                        Instr::ForLoop { counter, target } | Instr::ForLoopStep { counter, target },
                    ) if cur.is_some() && *target as usize == target_pc => {
                        Some(usize::from(*counter))
                    }
                    _ => None,
                };
                let claim = self.claims[bi].clone();
                if !self.keeps(&after, &claim, bi, exempt) {
                    return self.reconcile_into(target_pc, true);
                }
            }
        }
        let state = self.states(copy)[bi].clone();
        let saved = self.st.clone();
        let saved_raw = self.raw_fuel.clone();
        let mut clean = Vec::new();
        for r in 0..self.an.nregs {
            let live = self.an.live(start, r);
            match state[r] {
                Ab::Reg(k) => {
                    if self.must_be_clean(copy, bi, r) {
                        self.flush(r);
                    }
                    match self.st[r].k {
                        Some(c) if c == k => {}
                        Some(_) => return Err(format!("register {r} class mismatch at {start}")),
                        None => {
                            self.raw_fuel = Some("fuel".to_string());
                            let pc = self.pc;
                            self.pc = target_pc;
                            let got = self.get(r, k);
                            self.pc = pc;
                            self.raw_fuel = saved_raw.clone();
                            if got.is_none() {
                                return Err("unexpected class".to_string());
                            }
                        }
                    }
                }
                Ab::Mem => {
                    if live {
                        self.flush(r);
                    }
                }
                Ab::Plain => {
                    if self.st[r].heap {
                        clean.push(r);
                        self.st[r].heap = false;
                    }
                }
                Ab::Unset => return Err(format!("edge into unanalyzed block at {start}")),
            }
        }
        // Stale heap values the interpreter would drop later, at no
        // difference it could tell (`Analysis::drop_ok`, "Dropping dead
        // values early" in `docs/spark/jit.md`): dropped here.
        let (drops, clean): (Vec<usize>, Vec<usize>) = clean
            .into_iter()
            .partition(|&r| self.an.drop_ok.get(bi).is_some_and(|b| b.get(r)));
        if !drops.is_empty() {
            let tags: Vec<String> = drops.iter().map(|r| format!("base[{r}].tag")).collect();
            self.emit(&format!(
                "if (SPK_UNLIKELY(({}) & {TAG_FIRST_HEAP})) {{",
                tags.join(" | ")
            ));
            for &r in &drops {
                self.drop_check(&Self::slot(r));
            }
            self.emit("}");
        }
        if !clean.is_empty() {
            if !copy && self.plain.is_some() && !self.enter_plain_copy(target_pc, &clean)? {
                // No plain copy fits: leave if a dead register is dirty.
                self.raw_fuel = Some("fuel".to_string());
                self.require_clean(&clean, target_pc);
                self.raw_fuel = saved_raw.clone();
            } else if copy || self.plain.is_none() {
                self.raw_fuel = Some("fuel".to_string());
                self.require_clean(&clean, target_pc);
                self.raw_fuel = saved_raw;
            }
        }
        let p = if copy { "P" } else { "B" };
        let clean: Vec<bool> = self.st.iter().map(|s| !s.heap).collect();
        if let Some(l) = pre {
            let fail = self.label("L");
            self.preheader(l, &fail);
            let mut after = self.facts.clone();
            self.loop_facts(l, &mut after);
            after.clean = clean;
            self.emit(&format!("goto B{bi};"));
            self.add_incoming(false, bi, &after);
            // A failed check: the plain copy, from the reconciled state.
            self.emit(&format!("{fail}: ;"));
            self.reconcile_into(target_pc, true)?;
        } else {
            self.emit(&format!("goto {p}{bi};"));
            if copy {
                self.want_p[bi] = true;
            }
            let mut facts = self.facts.clone();
            facts.clean = clean;
            self.add_incoming(copy, bi, &facts);
        }
        self.st = saved;
        Ok(())
    }

    /// Meets `facts` into what the forward edges into block `bi` of copy
    /// `copy` bring.
    fn add_incoming(&mut self, copy: bool, bi: usize, facts: &Facts) {
        match self.incoming.get_mut(&(copy, bi)) {
            Some(f) => f.meet(facts),
            None => {
                self.incoming.insert((copy, bi), facts.clone());
            }
        }
    }

    // ---- loop pre-headers ----

    /// Chooses the loops whose pre-headers prove hoisted facts
    /// (`Analysis::loops`) and declares the facts' C locals.
    fn plan_loops(&mut self) {
        let an = self.an;
        for lp in &an.loops {
            let h = lp.header;
            let counter = lp.counted.filter(|_| lp.entry == h).and_then(|c| {
                let regs = if c.step { 3 } else { 2 };
                (0..regs)
                    .all(|i| matches!(self.entry[h].get(c.counter + i), Some(Ab::Reg(Class::Int))))
                    .then_some((c.counter, c.step))
            });
            let mut arrs = Vec::new();
            if self.lay.is_some() {
                for a in &lp.arrays {
                    let src = match a.src {
                        analysis::HoistSrc::Reg(r) => ArrSrc::Reg(r),
                        analysis::HoistSrc::Global(g) => ArrSrc::Global(g),
                    };
                    if self.arr_slot(src).is_none() {
                        continue;
                    }
                    let kind = match a.kind {
                        analysis::HoistKind::Plain(k) => raw_kind(k),
                        analysis::HoistKind::Values => KIND_VALUES,
                    };
                    let id = self.new_fact(&[
                        ("const char*", "in"),
                        ("char*", "data"),
                        ("uint64_t", "len"),
                    ]);
                    arrs.push(Hoist {
                        src,
                        kind,
                        write: a.write,
                        id,
                        ranged: a.ranged && counter.is_some(),
                    });
                }
            }
            if arrs.is_empty() && !lp.no_critical {
                continue;
            }
            self.loops.push(LoopC {
                header: h,
                entry: lp.entry,
                last: lp.last,
                arrs,
                counter,
                no_critical: lp.no_critical,
            });
        }
        // A loop header (a block entered by a back edge) inside such loops
        // assumes their facts; the edges into it check that they hold.
        for bi in 0..an.blocks.len() {
            if an.blocks[bi].preds.iter().any(|&p| p >= bi) {
                self.claims[bi] = (0..self.loops.len())
                    .filter(|&l| self.loops[l].header <= bi && bi <= self.loops[l].last)
                    .collect();
            }
        }
    }

    /// Adds the hoisted facts of loop `l` (keyed on the registers as they
    /// are now) to `into`.
    fn loop_facts(&self, l: usize, into: &mut Facts) {
        let lp = &self.loops[l];
        for a in &lp.arrs {
            let key = self.arr_key(a.src);
            into.arrs.retain(|f| f.key != key);
            into.arrs.push(ArrFact {
                key,
                kind: a.kind,
                write: a.write,
                id: a.id,
                src: a.src,
            });
            if let (true, Some((c, _))) = (a.ranged, lp.counter) {
                let r = RangeFact {
                    arr: key,
                    idx: c,
                    idx_gen: self.gens[c],
                };
                if !into.ranges.contains(&r) {
                    into.ranges.push(r);
                }
            }
        }
        into.no_critical |= lp.no_critical;
    }

    /// Whether `facts` hold every hoisted fact of the loops `loops` on an
    /// edge into block `bi` (`exempt`: the counter a `ForLoop` back edge
    /// into `bi` just advanced, still in range).
    fn keeps(&self, facts: &Facts, loops: &[usize], bi: usize, exempt: Option<usize>) -> bool {
        loops.iter().all(|&l| {
            let lp = &self.loops[l];
            (!lp.no_critical || facts.no_critical)
                && lp.arrs.iter().all(|a| {
                    let key = self.arr_key(a.src);
                    let arr = facts.arrs.iter().any(|f| {
                        f.key == key && f.id == a.id && f.kind == a.kind && (f.write || !a.write)
                    });
                    let range = match (a.ranged, lp.counter) {
                        (true, Some((c, _))) => {
                            (lp.header == bi && exempt == Some(c))
                                || facts.ranges.contains(&RangeFact {
                                    arr: key,
                                    idx: c,
                                    idx_gen: self.gens[c],
                                })
                        }
                        _ => true,
                    };
                    arr && range
                })
        })
    }

    /// The checks of loop `l`'s pre-header, in the loop entry's state:
    /// each hoisted array's tag, storage kind and borrow state, that every
    /// value a counted loop's counter takes indexes the ranged ones in
    /// bounds, and that no write-back sequence is open. A failed check
    /// jumps to `fail`. Nothing here has an effect the interpreter could
    /// see: a failure only selects the plain copy.
    fn preheader(&mut self, l: usize, fail: &str) {
        let lp = self.loops[l].clone();
        let on = Fail::Slow(fail.to_string());
        for a in &lp.arrs {
            let Some(slot) = self.arr_slot(a.src) else {
                continue;
            };
            self.prove_array(a.id, &slot, a.kind, a.write, &on);
            if let (true, Some((c, step))) = (a.ranged, lp.counter) {
                // Every value the counter takes at the header lies in
                // `[x, max(x + 1, end))` (it only grows, and stays below
                // `end`): all are below `len` if `x` is (unsigned, so
                // `x >= 0` too) and `end <= len`.
                let x = self.var(c, Class::Int);
                let end = self.var(c + 1, Class::Int);
                let id = a.id;
                let mut cond =
                    format!("((uint64_t){x} >= f{id}_len) | ({end} > (int64_t)f{id}_len)");
                if step {
                    // A positive step, and both it and the length at most
                    // 2^62: then `x + step` cannot overflow while `x <
                    // len`, and the loop's `ForLoopStep` adds plainly.
                    let s = self.var(c + 2, Class::Int);
                    let _ = write!(
                        cond,
                        " | ({s} <= 0) | ({s} > STEP_MAX_) | (f{id}_len > (uint64_t)STEP_MAX_)"
                    );
                    cond = cond.replace("STEP_MAX_", "(INT64_C(1) << 62)");
                }
                self.check(&cond, &on);
            }
        }
        if lp.no_critical {
            self.check("SPK_CTX8(ctx, SPK_OFF_CRITICAL) != 0", &on);
        }
    }

    /// On an edge of the main copy whose target assumes the dead registers
    /// `clean` hold no heap value: if one does, continue in the plain copy
    /// (whose states assume nothing about them). `false` (nothing
    /// emitted) if the edge cannot reach the plain copy.
    fn enter_plain_copy(&mut self, target_pc: usize, clean: &[usize]) -> R<bool> {
        let tags: Vec<String> = clean.iter().map(|r| format!("base[{r}].tag")).collect();
        let mark = self.out.len();
        let st = self.st.clone();
        let want = self.want_p.clone();
        let incoming = self.incoming.clone();
        self.emit(&format!(
            "if (SPK_UNLIKELY(({}) & {TAG_FIRST_HEAP})) {{",
            tags.join(" | ")
        ));
        for &r in clean {
            self.st[r].heap = true;
        }
        let ok = self.reconcile_into(target_pc, true).is_ok();
        self.st = st;
        if !ok {
            self.out.truncate(mark);
            self.want_p = want;
            self.incoming = incoming;
            return Ok(false);
        }
        self.emit("}");
        Ok(true)
    }

    /// Ends the block with a conditional branch.
    fn branch(&mut self, cond: &str, taken: usize, fall: usize) -> R<()> {
        self.emit(&format!("if ({cond}) {{"));
        self.reconcile_and_jump(taken)?;
        self.emit("}");
        self.reconcile_and_jump(fall)?;
        self.dead = true;
        Ok(())
    }

    fn jump_to(&mut self, target: usize) -> R<()> {
        self.reconcile_and_jump(target)?;
        self.dead = true;
        Ok(())
    }

    // ---- function structure ----

    /// Emits the whole function: prototype, locals and body.
    #[allow(clippy::too_many_lines)]
    pub(super) fn build(mut self) -> R<(String, Vec<Vec<bool>>)> {
        let f = self.f;
        self.plan_loops();
        self.cur = None;
        // Native call entry: the plain parameters arrive as C arguments.
        if self.clean_entry {
            self.emit("(void)entry;");
        } else {
            self.emit("if (entry != 0) goto dispatch;");
        }
        self.st = vec![MEM; self.an.nregs];
        if self.clean_entry {
            // The caller proved the frame free of heap values but for the
            // heap parameters (see `Names::clean`).
            for (r, s) in self.st.iter_mut().enumerate() {
                s.heap = f.params.get(r).is_some_and(|ty| Class::of(ty).is_none());
            }
        }
        for (r, ty) in f.params.iter().enumerate() {
            if let Some(k) = Class::of(ty) {
                let v = self.var(r, k);
                self.emit(&format!("{v} = p{r};"));
                self.set(
                    r,
                    Rs {
                        k: Some(k),
                        dirty: true,
                        heap: false,
                    },
                );
            }
        }
        // A function that makes calls checks the native stack floor at a
        // native call: C frame sizes are not known here, so the depth
        // budget alone cannot bound them (see `docs/spark/aot.md`). Leaf
        // functions rely on the floor's reserve, like the JIT's.
        if f.code.iter().any(|i| matches!(i, Instr::Call { .. })) {
            self.raw_fuel = Some("fuel".to_string());
            self.pc = 0;
            self.guard_soft(
                "SPK_SP() < SPK_CTXU(ctx, SPK_OFF_STACK_FLOOR) + ((uint64_t)depth << SPK_LOG_FRAME_UNIT)",
                0,
                ctx::SOFT_LIMIT,
            );
            self.raw_fuel = None;
        }
        self.entry_drops();
        self.reconcile_and_jump(0)?;

        for bi in 0..self.an.blocks.len() {
            self.block(bi)?;
        }

        // Interpreter entries: load the cached registers of the entry
        // point's state from memory. After the blocks, so that their
        // edges are checked against what the blocks assumed.
        self.cur = None;
        self.in_dispatch = true;
        self.dead = false;
        let entries = if self.clean_entry {
            Vec::new()
        } else {
            self.emit("dispatch:");
            self.emit("switch (entry) {");
            self.an.entries.clone()
        };
        for (i, &epc) in entries.iter().enumerate() {
            if i == 0 {
                self.emit("default:");
            }
            self.emit(&format!("case {}: {{", i + 1));
            self.st = vec![MEM; self.an.nregs];
            // The stubs prove nothing.
            self.facts = Facts::default();
            let bi = self.an.block_of[epc];
            self.raw_fuel = Some("fuel".to_string());
            self.pc = epc;
            for r in 0..self.an.nregs {
                if let Ab::Reg(k) = self.entry[bi][r] {
                    self.get(r, k).ok_or("entry class")?;
                }
            }
            self.raw_fuel = None;
            if epc == 0 {
                self.entry_drops();
            }
            self.reconcile_and_jump(epc)?;
            self.emit("}");
        }
        if !self.clean_entry {
            self.emit("}");
        }
        self.in_dispatch = false;
        // The plain copy: every block reachable from an edge into it, in
        // order (so that forward edges carry their facts).
        if self.want_p.contains(&true) {
            let n = self.an.blocks.len();
            let mut need = self.want_p.clone();
            let mut stack: Vec<usize> = (0..n).filter(|&b| need[b]).collect();
            while let Some(b) = stack.pop() {
                for &t in &self.an.blocks[b].succs {
                    if t < n && !need[t] {
                        need[t] = true;
                        stack.push(t);
                    }
                }
            }
            self.copy = true;
            for (bi, &needed) in need.iter().enumerate() {
                if needed {
                    self.block(bi)?;
                }
            }
            if self.want_p.iter().zip(&need).any(|(&w, &n)| w && !n) {
                return Err("edge into an unemitted plain block".to_string());
            }
        }

        // Locals are bounded so that one C frame stays well inside the
        // reserve below the stack floor (`stack::RESERVE`), also when the
        // C compiler inlines a few callees into it.
        let bytes: usize = self.vars.values().map(|&k| local_size(k)).sum();
        if bytes > MAX_LOCAL_BYTES {
            return Err(format!("{bytes} bytes of locals"));
        }
        // Assemble: prototype, helper table and globals, locals, body.
        let mut s = String::new();
        let flat = self.names.flat.get(self.fidx).copied().unwrap_or(0);
        let straight = flat > 0 && flat as usize <= INLINE_FLAT;
        let spec = if bytes > INLINE_LOCAL_BYTES {
            "SPK_NOINLINE"
        } else if straight {
            // A straight function (no loop, calls only of straight
            // functions, so never recursive: `analysis::Callees`) that
            // stays small with its callees inlined: always inlined. The
            // compiler's own limit refuses one whose cold exits make it
            // look big, which costs a call, the argument stores and a
            // fuel check that the caller's check covers.
            "SPK_FORCE_INLINE"
        } else if f.code.len() <= INLINE_CODE {
            // Optimizing compilers inline a function they are not asked
            // to only if it is tiny; small script functions (accessors,
            // math helpers) gain the most from it.
            "inline"
        } else {
            ""
        };
        // The prototype starts with `static`; the specifier goes after it.
        let proto = Self::prototype_of(self.names.prefix, self.fidx, f, self.clean_entry);
        match proto.strip_prefix("static ") {
            Some(rest) if !spec.is_empty() => {
                let _ = write!(s, "static {spec} {rest}");
            }
            _ => s.push_str(&proto),
        }
        s.push_str(" {\n");
        s.push_str("  SV* const G = SPK_CTXP(SV*, ctx, SPK_OFF_GLOBALS); (void)G;\n");
        s.push_str("  const uintptr_t* const spk_h_tbl = SPK_CTXP(const uintptr_t*, ctx, SPK_OFF_HELPERS); (void)spk_h_tbl;\n");
        for (&(r, _), &k) in &self.vars {
            let _ = writeln!(
                s,
                "  {} r{r}{} = spk_zero_{}();",
                ctype(k),
                csuf(k),
                csuf(k)
            );
        }
        for d in &self.fact_decls {
            let _ = writeln!(s, "  {d}");
        }
        s.push_str(&self.out);
        s.push_str("}\n");
        Ok((s, self.lost))
    }

    /// At the start of the function (native entry or interpreter entry at
    /// pc 0): drops the stale heap values the interpreter would drop
    /// later, at no difference it could tell (`Analysis::entry_drops`,
    /// "Dropping dead values early" in `docs/spark/jit.md`), after one
    /// combined check, so that the body defines those registers without
    /// drop checks.
    fn entry_drops(&mut self) {
        let drops: Vec<usize> = (0..self.an.nregs)
            .filter(|&r| self.an.entry_drops.get(r) && self.st[r].k.is_none() && self.st[r].heap)
            .take(MAX_ENTRY_DROPS)
            .collect();
        if drops.is_empty() {
            return;
        }
        let tags: Vec<String> = drops.iter().map(|r| format!("base[{r}].tag")).collect();
        let regs: Vec<String> = drops.iter().map(ToString::to_string).collect();
        self.emit(&format!(
            "{{ static const uint16_t dr_[] = {{{}}}; if (SPK_UNLIKELY(({}) & {TAG_FIRST_HEAP}) && spk_drop_slots(ctx, base, dr_, {}) < 0) return {}; }}",
            regs.join(", "),
            tags.join(" | "),
            drops.len(),
            self.fail_ret
        ));
        for &r in &drops {
            self.st[r].heap = false;
        }
    }

    /// Translates block `bi`.
    fn block(&mut self, bi: usize) -> R<()> {
        let copy = self.copy;
        let entry_state = self.states(copy)[bi].clone();
        if entry_state.iter().all(|a| *a == Ab::Unset) && self.an.nregs > 0 {
            return Ok(());
        }
        self.emit(&format!("{}{bi}: ;", if copy { "P" } else { "B" }));
        self.st = entry_state
            .iter()
            .enumerate()
            .map(|(r, a)| match a {
                Ab::Reg(k) => Rs {
                    k: Some(*k),
                    dirty: !self.must_be_clean(copy, bi, r),
                    heap: false,
                },
                Ab::Plain => Rs {
                    k: None,
                    dirty: false,
                    heap: false,
                },
                Ab::Mem | Ab::Unset => MEM,
            })
            .collect();
        self.dead = false;
        let (start, end) = (self.an.blocks[bi].start, self.an.blocks[bi].end);
        // Facts flow forward: an entry point (reached from the entry
        // stubs, which prove nothing) or a loop header starts without any.
        // A loop header in the main copy of loops with pre-headers starts
        // with their hoisted facts (every edge into it checked them).
        self.cur = Some(bi);
        let carried = self.incoming.remove(&(copy, bi));
        let entry = self.an.entries.binary_search(&start).is_ok();
        let back = self.an.blocks[bi].preds.iter().any(|&p| p >= bi);
        self.facts = if entry || back {
            let mut f = Facts::default();
            if !copy {
                for l in self.claims[bi].clone() {
                    self.loop_facts(l, &mut f);
                }
                // Clean registers: what the edges emitted so far bring
                // (later ones are checked against it), within the mask.
                let mut cl = carried
                    .map(|c| c.clean)
                    .filter(|c| c.len() == self.an.nregs)
                    .unwrap_or_else(|| vec![false; self.an.nregs]);
                for (c, m) in cl.iter_mut().zip(&self.mask[bi]) {
                    *c &= *m;
                }
                self.clean_claim[bi] = Some(cl.clone());
                f.clean = cl;
            }
            f
        } else {
            carried.unwrap_or_default()
        };
        for r in 0..self.an.nregs {
            if self.facts.clean.get(r) == Some(&true) && self.st[r].k.is_none() {
                self.st[r].heap = false;
            }
        }
        for pc in start..end {
            self.pc = pc;
            if self.an.seg_start[pc] {
                self.charge(pc);
            }
            self.instr(pc)?;
            if self.dead {
                break;
            }
        }
        if !self.dead {
            self.jump_to(end)?;
        }
        Ok(())
    }

    /// Charges the fuel segment starting at `pc`.
    fn charge(&mut self, pc: usize) {
        let n = i64::from(self.an.charged_after[pc]);
        let need = i64::from(self.an.fuel_check[pc]);
        if need > 0 {
            self.raw_fuel = Some("fuel".to_string());
            self.guard_soft(&format!("fuel < {need}"), pc, ctx::SOFT_LIMIT);
            self.raw_fuel = None;
        }
        self.emit(&format!("fuel -= {n};"));
    }

    // ---- instructions ----

    fn op(&mut self, r: Reg, k: Class) -> Option<String> {
        let v = self.get(usize::from(r), k);
        if v.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        v
    }

    fn fconst(&mut self, k: u16) -> Option<f64> {
        let c = self.f.fconsts.get(usize::from(k)).copied();
        if c.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        c
    }

    fn iconst_pool(&mut self, k: u16) -> Option<i64> {
        let c = self.f.iconsts.get(usize::from(k)).copied();
        if c.is_none() {
            let pc = self.pc;
            self.force_deopt(pc);
        }
        c
    }

    fn effect(&self, pc: usize) -> analysis::Effect {
        analysis::effect(
            &analysis::Ctx {
                module: self.module,
                f: self.f,
                inline: self.an.inline,
                spec: &self.an.spec,
            },
            pc,
            &self.f.code[pc],
            &St(&self.st),
        )
    }

    /// Binary operation of two plain operands into a plain result.
    fn bin(&mut self, dst: Reg, a: Reg, b: Reg, ka: Class, kb: Class, kr: Class, f: &str) {
        let Some(x) = self.op(a, ka) else { return };
        let Some(y) = self.op(b, kb) else { return };
        let e = f.replace("$a", &x).replace("$b", &y);
        self.def(usize::from(dst), kr, &e);
    }

    /// Unary operation.
    fn un(&mut self, dst: Reg, a: Reg, ka: Class, kr: Class, f: &str) {
        let Some(x) = self.op(a, ka) else { return };
        let e = f.replace("$a", &x);
        self.def(usize::from(dst), kr, &e);
    }

    /// Componentwise vector operation (`scalar`: `b` is a float).
    fn vec_op(&mut self, k: Class, dst: Reg, a: Reg, b: Reg, scalar: bool, op: &str) {
        let Some(x) = self.op(a, k) else { return };
        let comps = comps(k);
        let e = if scalar {
            let Some(y) = self.op(b, Class::Float) else {
                return;
            };
            let parts: Vec<String> = comps
                .iter()
                .map(|c| format!("{x}.{c} {op} (float){y}"))
                .collect();
            format!("({}){{{}}}", ctype(k), parts.join(", "))
        } else {
            let Some(y) = self.op(b, k) else { return };
            let parts: Vec<String> = comps
                .iter()
                .map(|c| format!("{x}.{c} {op} {y}.{c}"))
                .collect();
            format!("({}){{{}}}", ctype(k), parts.join(", "))
        };
        self.def(usize::from(dst), k, &e);
    }

    fn vec_k(&mut self, k: Class, dst: Reg, a: Reg, c: u16, op: &str) {
        let Some(x) = self.op(a, k) else { return };
        let Some(c) = self.fconst(c) else { return };
        #[allow(clippy::cast_possible_truncation)]
        let y = f32_lit(c as f32);
        let parts: Vec<String> = comps(k)
            .iter()
            .map(|cn| format!("{x}.{cn} {op} {y}"))
            .collect();
        let e = format!("({}){{{}}}", ctype(k), parts.join(", "));
        self.def(usize::from(dst), k, &e);
    }

    /// Runs the instruction through the step helper.
    fn step(&mut self, pc: usize, e: &analysis::Effect) -> R<()> {
        self.limit_dirty(pc);
        for &(r, u) in &e.uses {
            if matches!(u, Use::Mem | Use::Peek) {
                self.flush(usize::from(r));
            }
        }
        if let Instr::CallBuiltin { args, .. } | Instr::CallHost { args, .. } = self.f.code[pc] {
            for r in usize::from(args)..self.an.nregs {
                self.flush(r);
            }
        }
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let x = self.exit_code(pc, None);
        let fr = self.fail_ret.clone();
        let fast = match self.f.code[pc] {
            Instr::ForEach { base, .. } if self.lay.is_some() => {
                self.for_each_values(base);
                true
            }
            _ => false,
        };
        self.emit(&format!(
            "{{ int64_t h_ = SPK_H(ctx, {}, spk_h_step)(ctx, base, {}, {pc}, fuel + {rest});",
            H::Step as usize,
            self.fidx
        ));
        self.emit(&format!(
            "if (SPK_UNLIKELY(h_ < 0)) {{ if (h_ == -2) {x} return {fr}; }}"
        ));
        self.emit(&format!("fuel = h_ - {rest}; }}"));
        if fast {
            self.emit("} }");
        }
        if let Some(from) = e.clobber_from {
            for r in usize::from(from)..self.an.nregs {
                self.def_mem(r);
            }
        }
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        self.cover_after(pc);
        if let Instr::ForEach { target, .. } | Instr::ForMap { target, .. } = self.f.code[pc] {
            self.branch(
                "SPK_CTXU(ctx, SPK_OFF_SCRATCH) != 0",
                target as usize,
                pc + 1,
            )?;
        }
        Ok(())
    }

    /// Translates the instruction at `pc`, then ends the facts it may
    /// invalidate (`analysis::fact_kills`; inline stores leave exactly the
    /// facts that hold on both of their paths themselves).
    fn instr(&mut self, pc: usize) -> R<()> {
        let e = self.effect(pc);
        let instr = self.f.code[pc];
        if matches!(instr, Instr::ForEach { .. }) {
            self.facts.clear();
        }
        self.instr_inner(pc, &e)?;
        let k = analysis::fact_kills(&instr, e.plan, false);
        let store = e.plan == Plan::Inline
            && matches!(
                instr,
                Instr::SetIndex { .. }
                    | Instr::SetIndexField { .. }
                    | Instr::SetGlobalIndexField { .. }
                    | Instr::SetField { .. }
            );
        if store {
            return Ok(());
        }
        if k.all {
            self.facts.clear();
        } else if k.elements {
            self.facts.elems.clear();
            self.facts.fields.clear();
        }
        Ok(())
    }

    fn instr_inner(&mut self, pc: usize, e: &analysis::Effect) -> R<()> {
        use Class as K;
        use Instr as I;
        let instr = self.f.code[pc];
        let e = e.clone();
        if e.plan == Plan::Inline {
            return self.inline(pc, &e);
        }
        if matches!(e.plan, Plan::Step | Plan::Copy) {
            if let I::GetGlobal { dst, idx } = instr
                && self.lay.is_some()
            {
                return self.get_global_fast(pc, &e, dst, idx);
            }
            if self.lean(pc, &e)? {
                return Ok(());
            }
            return self.step(pc, &e);
        }
        let u = usize::from;
        match instr {
            I::Move { dst, src } => {
                if dst != src {
                    let k = self.st[u(src)].k.ok_or("move plan")?;
                    let Some(v) = self.op(src, k) else {
                        return Ok(());
                    };
                    self.def(u(dst), k, &v);
                }
            }
            I::LoadInt { dst, value } => self.def(u(dst), K::Int, &i64_lit(i64::from(value))),
            I::LoadBool { dst, value } => self.def(u(dst), K::Bool, &u8::from(value).to_string()),
            I::LoadSelf { dst } => {
                self.def(u(dst), K::Entity, "SPK_CTXI(ctx, SPK_OFF_SELF)");
            }
            I::LoadConst { dst, idx } => {
                let Some(c) = self.f.consts.get(usize::from(idx)) else {
                    self.force_deopt(pc);
                    return Ok(());
                };
                let (k, v) = const_expr(c).ok_or("constant plan")?;
                self.def(u(dst), k, &v);
            }
            I::GetGlobal { dst, idx } => {
                let k = self.global_class(idx).ok_or("global plan")?;
                self.guard(&format!("G[{idx}].tag != {}", class_tag(k)), pc);
                self.def(u(dst), k, &format!("G[{idx}].u.{}", member(k)));
            }
            I::SetGlobal { idx, src } => {
                let k = self.global_class(idx).ok_or("global plan")?;
                let Some(v) = self.op(src, k) else {
                    return Ok(());
                };
                self.drop_check(&format!("(G + {idx})"));
                self.emit(&format!("spk_st_{}(G + {idx}, {v});", csuf(k)));
                self.end_critical(pc);
            }
            I::IntToFloat { dst, src } => self.un(dst, src, K::Int, K::Float, "(double)$a"),
            I::Not { dst, src } => self.un(dst, src, K::Bool, K::Bool, "(uint8_t)($a ^ 1)"),
            I::NegInt { dst, src } => self.un(dst, src, K::Int, K::Int, "spk_neg($a)"),
            I::NegFloat { dst, src } => self.un(dst, src, K::Float, K::Float, "-$a"),
            I::NegVec2 { dst, src } => {
                self.un(dst, src, K::Vec2, K::Vec2, "(spk_v2){-$a.x, -$a.y}");
            }
            I::NegVec3 { dst, src } => {
                self.un(dst, src, K::Vec3, K::Vec3, "(spk_v3){-$a.x, -$a.y, -$a.z}");
            }
            I::AddInt { dst, a, b } => {
                self.bin(dst, a, b, K::Int, K::Int, K::Int, "spk_add($a, $b)")
            }
            I::SubInt { dst, a, b } => {
                self.bin(dst, a, b, K::Int, K::Int, K::Int, "spk_sub($a, $b)")
            }
            I::MulInt { dst, a, b } => {
                self.bin(dst, a, b, K::Int, K::Int, K::Int, "spk_mul($a, $b)")
            }
            I::BitAnd { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Int, "($a & $b)"),
            I::BitOr { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Int, "($a | $b)"),
            I::BitXor { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Int, "($a ^ $b)"),
            I::Shl { dst, a, b } | I::Shr { dst, a, b } => {
                let Some(x) = self.op(a, K::Int) else {
                    return Ok(());
                };
                let Some(y) = self.op(b, K::Int) else {
                    return Ok(());
                };
                self.guard(&format!("(uint64_t){y} >= 64"), pc);
                let e = if matches!(instr, I::Shl { .. }) {
                    format!("(int64_t)((uint64_t){x} << {y})")
                } else {
                    format!("spk_sar({x}, {y})")
                };
                self.def(u(dst), K::Int, &e);
            }
            I::DivInt { dst, a, b } | I::RemInt { dst, a, b } => {
                let Some(x) = self.op(a, K::Int) else {
                    return Ok(());
                };
                let Some(y) = self.op(b, K::Int) else {
                    return Ok(());
                };
                self.guard(&format!("{y} == 0"), pc);
                let e = if matches!(instr, I::DivInt { .. }) {
                    format!("spk_div({x}, {y})")
                } else {
                    format!("spk_rem({x}, {y})")
                };
                self.def(u(dst), K::Int, &e);
            }
            I::AddFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Float, "($a + $b)")
            }
            I::SubFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Float, "($a - $b)")
            }
            I::MulFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Float, "($a * $b)")
            }
            I::DivFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Float, "($a / $b)")
            }
            I::RemFloat { dst, a, b } => {
                let call = format!("SPK_H(ctx, {}, spk_h_f2)($a, $b)", H::Fmod as usize);
                self.bin(dst, a, b, K::Float, K::Float, K::Float, &call);
            }
            I::LtInt { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Bool, "($a < $b)"),
            I::LeInt { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Bool, "($a <= $b)"),
            I::EqInt { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Bool, "($a == $b)"),
            I::NeInt { dst, a, b } => self.bin(dst, a, b, K::Int, K::Int, K::Bool, "($a != $b)"),
            I::LtFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Bool, "($a < $b)")
            }
            I::LeFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Bool, "($a <= $b)")
            }
            I::EqFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Bool, "($a == $b)")
            }
            I::NeFloat { dst, a, b } => {
                self.bin(dst, a, b, K::Float, K::Float, K::Bool, "($a != $b)")
            }
            I::Eq { dst, a, b } | I::Ne { dst, a, b } => {
                let k = self.st[u(a)].k.ok_or("eq plan")?;
                let Some(x) = self.op(a, k) else {
                    return Ok(());
                };
                let Some(y) = self.op(b, k) else {
                    return Ok(());
                };
                let eq = match k {
                    K::Bool | K::Int | K::Entity | K::Float => format!("({x} == {y})"),
                    _ => {
                        let parts: Vec<String> = comps(k)
                            .iter()
                            .map(|c| format!("({x}.{c} == {y}.{c})"))
                            .collect();
                        format!("({})", parts.join(" & "))
                    }
                };
                let e = if matches!(instr, I::Ne { .. }) {
                    format!("(uint8_t)!{eq}")
                } else {
                    format!("(uint8_t){eq}")
                };
                self.def(u(dst), K::Bool, &e);
            }
            I::AddVec2 { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, false, "+"),
            I::SubVec2 { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, false, "-"),
            I::MulVec2 { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, false, "*"),
            I::DivVec2 { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, false, "/"),
            I::MulVec2Float { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, true, "*"),
            I::DivVec2Float { dst, a, b } => self.vec_op(K::Vec2, dst, a, b, true, "/"),
            I::AddVec3 { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, false, "+"),
            I::SubVec3 { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, false, "-"),
            I::MulVec3 { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, false, "*"),
            I::DivVec3 { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, false, "/"),
            I::MulVec3Float { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, true, "*"),
            I::DivVec3Float { dst, a, b } => self.vec_op(K::Vec3, dst, a, b, true, "/"),
            I::AddIntImm { dst, a, imm } => {
                let e = format!("spk_add($a, {})", i64_lit(i64::from(imm)));
                self.un(dst, a, K::Int, K::Int, &e);
            }
            I::LtIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, "<"),
            I::LeIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, "<="),
            I::GtIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, ">"),
            I::GeIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, ">="),
            I::EqIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, "=="),
            I::NeIntImm { dst, a, imm } => self.cmp_imm(dst, a, imm, "!="),
            I::AddFloatK { dst, a, k } => self.fk(dst, a, k, "+", K::Float),
            I::SubFloatK { dst, a, k } => self.fk(dst, a, k, "-", K::Float),
            I::MulFloatK { dst, a, k } => self.fk(dst, a, k, "*", K::Float),
            I::DivFloatK { dst, a, k } => self.fk(dst, a, k, "/", K::Float),
            I::LtFloatK { dst, a, k } => self.fk(dst, a, k, "<", K::Bool),
            I::LeFloatK { dst, a, k } => self.fk(dst, a, k, "<=", K::Bool),
            I::GtFloatK { dst, a, k } => self.fk(dst, a, k, ">", K::Bool),
            I::GeFloatK { dst, a, k } => self.fk(dst, a, k, ">=", K::Bool),
            I::MulIntK { dst, a, k } => {
                let Some(c) = self.iconst_pool(k) else {
                    return Ok(());
                };
                let e = format!("spk_mul($a, {})", i64_lit(c));
                self.un(dst, a, K::Int, K::Int, &e);
            }
            I::DivIntK { dst, a, k } | I::RemIntK { dst, a, k } => {
                let div = matches!(instr, I::DivIntK { .. });
                let Some(c) = self.iconst_pool(k) else {
                    return Ok(());
                };
                if c == 0 {
                    self.force_deopt(pc);
                    return Ok(());
                }
                let e = match (c, div) {
                    (-1, true) => "spk_neg($a)".to_string(),
                    (-1, false) => "INT64_C(0)".to_string(),
                    (c, true) => format!("($a / {})", i64_lit(c)),
                    (c, false) => format!("($a % {})", i64_lit(c)),
                };
                self.un(dst, a, K::Int, K::Int, &e);
            }
            I::MulVec2FloatK { dst, a, k } => self.vec_k(K::Vec2, dst, a, k, "*"),
            I::DivVec2FloatK { dst, a, k } => self.vec_k(K::Vec2, dst, a, k, "/"),
            I::MulVec3FloatK { dst, a, k } => self.vec_k(K::Vec3, dst, a, k, "*"),
            I::DivVec3FloatK { dst, a, k } => self.vec_k(K::Vec3, dst, a, k, "/"),
            I::GetComp { dst, src, comp } => {
                let s = u(src);
                let x = match self.st[s].k {
                    Some(k @ (K::Vec2 | K::Vec3 | K::Quat)) if usize::from(comp) < width(k) => {
                        let v = self.var(s, k);
                        format!("(double){v}.{}", comps(k)[usize::from(comp)])
                    }
                    Some(_) => {
                        self.force_deopt(pc);
                        return Ok(());
                    }
                    None => {
                        self.guard_comp_tag(s, comp);
                        format!(
                            "(double)base[{s}].u.q.{}",
                            ["x", "y", "z", "w"][usize::from(comp)]
                        )
                    }
                };
                self.def(u(dst), K::Float, &x);
            }
            I::SetComp { dst, comp, src } => {
                let Some(x) = self.op(src, K::Float) else {
                    return Ok(());
                };
                let d = u(dst);
                match self.st[d].k {
                    Some(k @ (K::Vec2 | K::Vec3 | K::Quat)) if usize::from(comp) < width(k) => {
                        let v = self.var(d, k);
                        self.emit(&format!(
                            "{v}.{} = (float){x};",
                            comps(k)[usize::from(comp)]
                        ));
                        self.st[d].dirty = true;
                    }
                    Some(_) => self.force_deopt(pc),
                    None => {
                        self.guard_comp_tag(d, comp);
                        self.emit(&format!(
                            "base[{d}].u.q.{} = (float){x};",
                            ["x", "y", "z", "w"][usize::from(comp)]
                        ));
                    }
                }
            }
            I::Jump { target } => self.jump_to(target as usize)?,
            I::JumpIfFalse { cond, target } | I::JumpIfTrue { cond, target } => {
                let Some(c) = self.op(cond, K::Bool) else {
                    return Ok(());
                };
                if matches!(instr, I::JumpIfTrue { .. }) {
                    self.branch(&c, target as usize, pc + 1)?;
                } else {
                    self.branch(&c, pc + 1, target as usize)?;
                }
            }
            I::JumpUnlessLtInt { a, b, target } => self.jint(a, b, target, "<")?,
            I::JumpUnlessLeInt { a, b, target } => self.jint(a, b, target, "<=")?,
            I::JumpUnlessEqInt { a, b, target } => self.jint(a, b, target, "==")?,
            I::JumpUnlessNeInt { a, b, target } => self.jint(a, b, target, "!=")?,
            I::JumpUnlessLtIntImm { a, imm, target } => self.jimm(a, imm, target, "<")?,
            I::JumpUnlessLeIntImm { a, imm, target } => self.jimm(a, imm, target, "<=")?,
            I::JumpUnlessGtIntImm { a, imm, target } => self.jimm(a, imm, target, ">")?,
            I::JumpUnlessGeIntImm { a, imm, target } => self.jimm(a, imm, target, ">=")?,
            I::JumpUnlessEqIntImm { a, imm, target } => self.jimm(a, imm, target, "==")?,
            I::JumpUnlessNeIntImm { a, imm, target } => self.jimm(a, imm, target, "!=")?,
            I::JumpUnlessLtFloat { a, b, target } => self.jfloat(a, b, target, "<", false)?,
            I::JumpUnlessLeFloat { a, b, target } => self.jfloat(a, b, target, "<=", false)?,
            I::JumpUnlessEqFloat { a, b, target } => self.jfloat(a, b, target, "==", false)?,
            I::JumpUnlessNeFloat { a, b, target } => self.jfloat(a, b, target, "!=", false)?,
            I::JumpIfLtFloat { a, b, target } => self.jfloat(a, b, target, "<", true)?,
            I::JumpIfLeFloat { a, b, target } => self.jfloat(a, b, target, "<=", true)?,
            I::JumpUnlessLtFloatK { a, k, target } => self.jfk(a, k, target, "<", false)?,
            I::JumpUnlessLeFloatK { a, k, target } => self.jfk(a, k, target, "<=", false)?,
            I::JumpUnlessGtFloatK { a, k, target } => self.jfk(a, k, target, ">", false)?,
            I::JumpUnlessGeFloatK { a, k, target } => self.jfk(a, k, target, ">=", false)?,
            I::JumpIfLtFloatK { a, k, target } => self.jfk(a, k, target, "<", true)?,
            I::JumpIfLeFloatK { a, k, target } => self.jfk(a, k, target, "<=", true)?,
            I::JumpIfGtFloatK { a, k, target } => self.jfk(a, k, target, ">", true)?,
            I::JumpIfGeFloatK { a, k, target } => self.jfk(a, k, target, ">=", true)?,
            I::ForPrep { counter, target } => {
                let Some(x) = self.op(counter, K::Int) else {
                    return Ok(());
                };
                let Some(end) = self.op(counter + 1, K::Int) else {
                    return Ok(());
                };
                self.branch(&format!("{x} >= {end}"), target as usize, pc + 1)?;
            }
            I::ForLoop { counter, target } => {
                let Some(end) = self.op(counter + 1, K::Int) else {
                    return Ok(());
                };
                let Some(x) = self.op(counter, K::Int) else {
                    return Ok(());
                };
                self.def(u(counter), K::Int, &format!("spk_add({x}, 1)"));
                let n = self.var(u(counter), K::Int);
                self.branch(&format!("{n} < {end}"), target as usize, pc + 1)?;
            }
            I::ForPrepStep { counter, target } => {
                let Some(step) = self.op(counter + 2, K::Int) else {
                    return Ok(());
                };
                self.guard(&format!("{step} == 0"), pc);
                let Some(x) = self.op(counter, K::Int) else {
                    return Ok(());
                };
                let Some(end) = self.op(counter + 1, K::Int) else {
                    return Ok(());
                };
                let empty = format!("({step} > 0 ? {x} >= {end} : {x} <= {end})");
                self.branch(&empty, target as usize, pc + 1)?;
            }
            I::ForLoopStep { counter, target } => {
                let Some(end) = self.op(counter + 1, K::Int) else {
                    return Ok(());
                };
                let Some(step) = self.op(counter + 2, K::Int) else {
                    return Ok(());
                };
                let Some(x) = self.op(counter, K::Int) else {
                    return Ok(());
                };
                let more = self.label("m");
                let c = usize::from(counter);
                if self
                    .facts
                    .ranges
                    .iter()
                    .any(|f| f.idx == c && f.idx_gen == self.gens[c])
                {
                    // In range under the loop's pre-header, which also
                    // checked `0 < step <= 2^62` and `len <= 2^62`: `x <
                    // len`, so `x + step` cannot overflow.
                    self.emit(&format!(
                        "uint8_t {more}; {{ int64_t s_ = {x} + {step}; {more} = (uint8_t)(s_ < {end});"
                    ));
                    self.def(u(counter), K::Int, "s_");
                    self.emit("}");
                    self.branch(&more, target as usize, pc + 1)?;
                    return Ok(());
                }
                self.emit(&format!(
                    "uint8_t {more}; {{ int64_t s_; uint8_t of_ = spk_add_overflow({x}, {step}, &s_);"
                ));
                self.emit(&format!(
                    "{more} = (uint8_t)(({step} > 0 ? s_ < {end} : s_ > {end}) & !of_);"
                ));
                self.emit(&format!("s_ = of_ ? {x} : s_;"));
                self.def(u(counter), K::Int, "s_");
                self.emit("}");
                self.branch(&more, target as usize, pc + 1)?;
            }
            I::Call { func, args, dst } => self.call(pc, func, args, dst)?,
            I::CallBuiltin { builtin, args, dst } => self.builtin_window(builtin, args, dst)?,
            I::CallBuiltin1 { builtin, dst, src } => self.builtin1(builtin, dst, src)?,
            I::CallBuiltin2 { builtin, dst, a, b } => self.builtin2(builtin, dst, a, b)?,
            I::Switch { src, table } => {
                let Some(x) = self.op(src, K::Int) else {
                    return Ok(());
                };
                let Some(tbl) = self.f.jump_tables.get(usize::from(table)) else {
                    self.force_deopt(pc);
                    return Ok(());
                };
                if tbl.is_empty() {
                    return Err("empty jump table".to_string());
                }
                let n = tbl.len();
                self.guard(&format!("(uint64_t){x} >= {n}u"), pc);
                let tbl = tbl.clone();
                self.emit(&format!("switch ({x}) {{"));
                let mut done: Vec<u32> = Vec::new();
                for &t in &tbl {
                    if done.contains(&t) {
                        continue;
                    }
                    done.push(t);
                    for (j, &t2) in tbl.iter().enumerate() {
                        if t2 == t {
                            if j == 0 {
                                self.emit("default:");
                            }
                            self.emit(&format!("case {j}:"));
                        }
                    }
                    self.emit("{");
                    self.reconcile_and_jump(t as usize)?;
                    self.emit("}");
                }
                self.emit("}");
                self.dead = true;
            }
            I::Return { src } => self.ret(pc, Some(src))?,
            I::ReturnUnit => self.ret(pc, None)?,
            other => return Err(format!("no translation for {other:?}")),
        }
        Ok(())
    }

    fn cmp_imm(&mut self, dst: Reg, a: Reg, imm: i16, op: &str) {
        let e = format!("($a {op} {})", i64_lit(i64::from(imm)));
        self.un(dst, a, Class::Int, Class::Bool, &e);
    }

    fn fk(&mut self, dst: Reg, a: Reg, k: u16, op: &str, kr: Class) {
        let Some(c) = self.fconst(k) else { return };
        let e = format!("($a {op} {})", f64_lit(c));
        self.un(dst, a, Class::Float, kr, &e);
    }

    fn guard_comp_tag(&mut self, r: usize, comp: u8) {
        let (lo, n) = match comp {
            0 | 1 => (TAG_VEC2, 2),
            2 => (TAG_VEC3, 1),
            _ => (TAG_QUAT, 0),
        };
        let pc = self.pc;
        self.guard(&format!("(uint8_t)(base[{r}].tag - {lo}) > {n}"), pc);
    }

    fn global_class(&self, idx: u16) -> Option<Class> {
        self.module
            .globals
            .get(usize::from(idx))
            .and_then(|g| Class::of(&g.ty))
    }

    fn jint(&mut self, a: Reg, b: Reg, target: u16, op: &str) -> R<()> {
        let Some(x) = self.op(a, Class::Int) else {
            return Ok(());
        };
        let Some(y) = self.op(b, Class::Int) else {
            return Ok(());
        };
        let pc = self.pc;
        self.branch(&format!("{x} {op} {y}"), pc + 1, usize::from(target))
    }

    fn jimm(&mut self, a: Reg, imm: i16, target: u16, op: &str) -> R<()> {
        let Some(x) = self.op(a, Class::Int) else {
            return Ok(());
        };
        let pc = self.pc;
        self.branch(
            &format!("{x} {op} {}", i64_lit(i64::from(imm))),
            pc + 1,
            usize::from(target),
        )
    }

    fn jfloat(&mut self, a: Reg, b: Reg, target: u16, op: &str, when: bool) -> R<()> {
        let Some(x) = self.op(a, Class::Float) else {
            return Ok(());
        };
        let Some(y) = self.op(b, Class::Float) else {
            return Ok(());
        };
        let pc = self.pc;
        let c = format!("{x} {op} {y}");
        if when {
            self.branch(&c, usize::from(target), pc + 1)
        } else {
            self.branch(&c, pc + 1, usize::from(target))
        }
    }

    fn jfk(&mut self, a: Reg, k: u16, target: u16, op: &str, when: bool) -> R<()> {
        let Some(x) = self.op(a, Class::Float) else {
            return Ok(());
        };
        let Some(c) = self.fconst(k) else {
            return Ok(());
        };
        let pc = self.pc;
        let c = format!("{x} {op} {}", f64_lit(c));
        if when {
            self.branch(&c, usize::from(target), pc + 1)
        } else {
            self.branch(&c, pc + 1, usize::from(target))
        }
    }

    fn builtin1(&mut self, bi: Builtin, dst: Reg, src: Reg) -> R<()> {
        use Builtin as B;
        let (ka, kr) = analysis::inline1(bi).ok_or("builtin plan")?;
        let Some(x) = self.op(src, ka) else {
            return Ok(());
        };
        let e = match bi {
            B::Sqrt => format!("spk_sqrt({x})"),
            B::AbsFloat => format!("spk_fabs({x})"),
            B::Floor => format!("spk_floor({x})"),
            B::Ceil => format!("spk_ceil({x})"),
            B::AbsInt => format!("spk_iabs({x})"),
            B::FloatToInt => format!("spk_f2i({x})"),
            B::BoolToInt => format!("(int64_t){x}"),
            B::BoolToFloat => format!("({x} ? 1.0 : 0.0)"),
            B::Vec2Length => format!("(double)spk_sqrtf({x}.x * {x}.x + {x}.y * {x}.y)"),
            B::Vec2LengthSq => format!("(double)({x}.x * {x}.x + {x}.y * {x}.y)"),
            B::Vec3Length => {
                format!("(double)spk_sqrtf({x}.x * {x}.x + {x}.y * {x}.y + {x}.z * {x}.z)")
            }
            B::Vec3LengthSq => format!("(double)({x}.x * {x}.x + {x}.y * {x}.y + {x}.z * {x}.z)"),
            B::Vec2Normalized => format!("spk_norm2({x})"),
            B::Vec3Normalized => format!("spk_norm3({x})"),
            b => {
                let i = MATH1.iter().position(|m| *m == b).ok_or("builtin plan")?;
                format!("SPK_H(ctx, {}, spk_h_f1)({x})", H::Math1 as usize + i)
            }
        };
        self.def(usize::from(dst), kr, &e);
        Ok(())
    }

    fn builtin2(&mut self, bi: Builtin, dst: Reg, a: Reg, b: Reg) -> R<()> {
        use Builtin as B;
        let (ka, kb, kr) = analysis::inline2(bi).ok_or("builtin plan")?;
        let Some(x) = self.op(a, ka) else {
            return Ok(());
        };
        let Some(y) = self.op(b, kb) else {
            return Ok(());
        };
        let e = match bi {
            B::MinInt => format!("({x} < {y} ? {x} : {y})"),
            B::MaxInt => format!("({x} > {y} ? {x} : {y})"),
            B::Vec2New => format!("(spk_v2){{(float){x}, (float){y}}}"),
            B::Vec2Dot => format!("(double)({x}.x * {y}.x + {x}.y * {y}.y)"),
            B::Vec3Dot => format!("(double)({x}.x * {y}.x + {x}.y * {y}.y + {x}.z * {y}.z)"),
            B::Vec2Distance => format!("spk_dist2({x}, {y})"),
            B::Vec3Distance => format!("spk_dist3({x}, {y})"),
            B::Vec3Cross => format!("spk_cross3({x}, {y})"),
            b => {
                let i = MATH2.iter().position(|m| *m == b).ok_or("builtin plan")?;
                format!("SPK_H(ctx, {}, spk_h_f2)({x}, {y})", H::Math2 as usize + i)
            }
        };
        self.def(usize::from(dst), kr, &e);
        Ok(())
    }

    fn builtin_window(&mut self, bi: Builtin, args: Reg, dst: Reg) -> R<()> {
        use Builtin as B;
        let (ks, kr) = analysis::inline_window(bi).ok_or("builtin plan")?;
        let mut xs = Vec::new();
        for (i, k) in ks.iter().enumerate() {
            let Some(v) = self.op(args + i as Reg, *k) else {
                return Ok(());
            };
            xs.push(v);
        }
        let e = match bi {
            B::Vec3New => format!(
                "(spk_v3){{(float){}, (float){}, (float){}}}",
                xs[0], xs[1], xs[2]
            ),
            B::ClampInt | B::ClampFloat => {
                let (x, lo, hi) = (&xs[0], &xs[1], &xs[2]);
                format!("({x} < {lo} ? {lo} : ({x} > {hi} ? {hi} : {x}))")
            }
            B::Lerp => {
                let (a, b, t) = (&xs[0], &xs[1], &xs[2]);
                format!("({a} + ({b} - {a}) * {t})")
            }
            B::Vec2Lerp => format!("spk_lerp2({}, {}, {})", xs[0], xs[1], xs[2]),
            B::Vec3Lerp => format!("spk_lerp3({}, {}, {})", xs[0], xs[1], xs[2]),
            _ => return Err("builtin plan".to_string()),
        };
        self.def(usize::from(dst), kr, &e);
        Ok(())
    }

    // ---- helpers with their own entry points ----

    /// After a store that ends a write-back sequence: raises its deferred
    /// fault past `pc` if one is open.
    fn end_critical(&mut self, pc: usize) {
        if self.facts.no_critical {
            // A loop pre-header found no sequence open, and nothing in
            // the loop opens one.
            return;
        }
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let fr = self.fail_ret.clone();
        self.emit(&format!(
            "if (SPK_UNLIKELY(SPK_CTX8(ctx, SPK_OFF_CRITICAL))) {{ if (SPK_H(ctx, {}, spk_h_step)(ctx, base, {}, {pc}, fuel + {rest}) < 0) return {fr}; }}",
            H::EndCritical as usize,
            self.fidx
        ));
    }

    /// Leaves with the fault a lean helper recorded if `r < 0`.
    fn check_fault(&mut self, r: &str, pc: usize, fuel: Option<i64>) {
        let mut s = format!("if (SPK_UNLIKELY({r} < 0)) {{ ");
        if let Some(rest) = fuel {
            let _ = write!(s, "SPK_CTXI(ctx, SPK_OFF_EXIT_FUEL) = fuel + {rest}; ");
        }
        let _ = write!(
            s,
            "spk_fault(ctx, base, {}u, {}u); return {}; }}",
            pc + 1,
            self.fidx,
            self.fail_ret
        );
        self.emit(&s);
    }

    /// After a helper at `pc` whose successor is not a fuel check point.
    fn cover_after(&mut self, pc: usize) {
        let need = self.an.fuel_after.get(pc).copied().unwrap_or(0);
        if need == 0 {
            return;
        }
        let saved = self.raw_fuel.replace("fuel".to_string());
        self.guard_soft(&format!("fuel < {need}"), pc + 1, ctx::SOFT_LIMIT);
        self.raw_fuel = saved;
    }

    /// The index operand of an element access: `(value, by_value)`.
    fn index_arg(&mut self, idx: Reg) -> (String, &'static str) {
        let r = usize::from(idx);
        if self.st[r].k == Some(Class::Int) {
            (self.var(r, Class::Int), "1")
        } else {
            self.flush(r);
            (idx.to_string(), "0")
        }
    }

    /// The hottest heap instructions, through their lean helpers; `false`
    /// if `instr` is not one of them.
    fn lean(&mut self, pc: usize, e: &analysis::Effect) -> R<bool> {
        use Instr as I;
        let instr = self.f.code[pc];
        if !analysis::has_lean_helper(&instr) {
            return Ok(false);
        }
        if let I::ArrayPush { arr, src, take } = instr
            && self.lay.is_some()
            && let Some(k) = self.st[usize::from(src)].k
            && !self.st[usize::from(src)].heap
        {
            return self.push_fast(pc, e, arr, src, take, k);
        }
        if let I::ArrayPush {
            arr,
            src,
            take: true,
        } = instr
            && self.lay.is_some()
            && self.st[usize::from(src)].k.is_none()
            && arr != src
        {
            return self.push_move(pc, e, arr, src);
        }
        if let I::Move { dst, src } = instr
            && self.lay.is_some()
            && dst != src
            && self.st[usize::from(src)].k.is_none()
        {
            return self.move_fast(pc, e, dst, src);
        }
        self.lean_helper(pc, e)
    }

    /// `dst = G[idx]` of a global in memory: an array or struct copied
    /// with one more strong reference when the destination holds no heap
    /// value, as `Value::clone` does (what `move_fast` does for
    /// registers); anything else (strings, maps, a count about to
    /// overflow, a destination to drop) through the step helper.
    fn get_global_fast(&mut self, pc: usize, e: &analysis::Effect, dst: Reg, idx: u16) -> R<()> {
        let d = usize::from(dst);
        // What the step helper's path would write back, written on both.
        self.limit_dirty(pc);
        let free = if self.st[d].heap {
            format!("(base[{d}].tag < {TAG_FIRST_HEAP}) & ")
        } else {
            String::new()
        };
        self.emit(&format!(
            "{{ uint8_t ok_ = 0; SV* s_ = (G + {idx}); char* p_ = 0; int32_t c_off_ = 0;"
        ));
        self.emit(&format!(
            "if (s_->tag == {TAG_ARRAY}) {{ p_ = (char*)s_->u.p; c_off_ = SPK_L_ARR_STRONG; }} else if (s_->tag == {TAG_STRUCT}) {{ p_ = SPK_LDP(s_, SPK_L_FAT_ADDR); c_off_ = SPK_L_ST_STRONG; }}"
        ));
        self.emit(&format!(
            "if (SPK_LIKELY({free}(p_ != 0))) {{ uint64_t c_ = SPK_LDU64(p_, c_off_); if (SPK_LIKELY(c_ < (UINT64_MAX >> 1))) {{ SPK_STU64(p_, c_off_, c_ + 1); base[{d}] = *s_; ok_ = 1; }} }}"
        ));
        self.emit("if (SPK_UNLIKELY(!ok_)) {");
        self.step(pc, e)?;
        self.emit("} }");
        Ok(())
    }

    /// `dst = src` of a value in memory: an array or struct (an `Rc`
    /// clone: one more strong reference) copied in place when the
    /// destination holds no heap value, as `Value::clone` does; anything
    /// else (strings, maps, a count about to overflow, a destination to
    /// drop) the helper.
    fn move_fast(&mut self, pc: usize, e: &analysis::Effect, dst: Reg, src: Reg) -> R<bool> {
        let d = usize::from(dst);
        let free = if self.st[d].heap {
            format!("(base[{d}].tag < {TAG_FIRST_HEAP}) & ")
        } else {
            String::new()
        };
        self.emit(&format!(
            "{{ uint8_t ok_ = 0; SV* s_ = (base + {src}); char* p_ = 0; int32_t c_off_ = 0;"
        ));
        self.emit(&format!(
            "if (s_->tag == {TAG_ARRAY}) {{ p_ = (char*)s_->u.p; c_off_ = SPK_L_ARR_STRONG; }} else if (s_->tag == {TAG_STRUCT}) {{ p_ = SPK_LDP(s_, SPK_L_FAT_ADDR); c_off_ = SPK_L_ST_STRONG; }}"
        ));
        self.emit(&format!(
            "if (SPK_LIKELY({free}(p_ != 0))) {{ uint64_t c_ = SPK_LDU64(p_, c_off_); if (SPK_LIKELY(c_ < (UINT64_MAX >> 1))) {{ SPK_STU64(p_, c_off_, c_ + 1); base[{d}] = *s_; ok_ = 1; }} }}"
        ));
        self.emit("if (SPK_UNLIKELY(!ok_)) {");
        let ok = self.lean_helper(pc, e)?;
        if !ok {
            return Err("no move helper".to_string());
        }
        self.emit("} }");
        Ok(true)
    }

    /// The lean helper call of an instruction that has one.
    #[allow(clippy::too_many_lines)]
    fn lean_helper(&mut self, pc: usize, e: &analysis::Effect) -> R<bool> {
        use Instr as I;
        let instr = self.f.code[pc];
        for &(r, u) in &e.uses {
            if u == Use::Mem {
                self.flush(usize::from(r));
            }
        }
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        let mut metered = false;
        let mut plain_result = None;
        let mut branch_to = None;
        let call = match instr {
            I::GetMap { dst, map, key } | I::MapGetOr { dst, map, key } => {
                let default = i64::from(matches!(instr, I::MapGetOr { .. }));
                format!(
                    "SPK_H(ctx, {}, spk_h_6)(ctx, base, {dst}, {map}, {key}, {default})",
                    H::MapGet as usize
                )
            }
            I::MapHas { dst, map, key } | I::MapRemove { dst, map, key } => {
                let remove = i64::from(matches!(instr, I::MapRemove { .. }));
                plain_result = Some(dst);
                format!(
                    "SPK_H(ctx, {}, spk_h_5)(ctx, base, {map}, {key}, {remove})",
                    H::MapHas as usize
                )
            }
            I::SetMap { map, key, src } => {
                metered = true;
                format!(
                    "SPK_H(ctx, {}, spk_h_6)(ctx, base, {map}, {key}, {src}, fuel + {rest})",
                    H::SetMap as usize
                )
            }
            I::NewStruct {
                dst,
                start,
                ty: what,
            }
            | I::NewVariant {
                dst,
                start,
                ctor: what,
            }
            | I::NewArray {
                dst,
                start,
                count: what,
            } => {
                let kind = match instr {
                    I::NewStruct { .. } => super::super::helpers::NEW_STRUCT,
                    I::NewVariant { .. } => super::super::helpers::NEW_VARIANT,
                    _ => super::super::helpers::NEW_ARRAY,
                };
                metered = true;
                format!(
                    "SPK_H(ctx, {}, spk_h_7)(ctx, base, {kind}, {dst}, {start}, {what}, fuel + {rest})",
                    H::NewValue as usize
                )
            }
            I::ArrayPush { arr, src, take } => {
                metered = true;
                format!(
                    "SPK_H(ctx, {}, spk_h_6)(ctx, base, {arr}, {src}, {}, fuel + {rest})",
                    H::Push as usize,
                    i64::from(take)
                )
            }
            I::CallBuiltin1 {
                builtin: Builtin::ArrayPop,
                dst,
                src,
            } => format!(
                "SPK_H(ctx, {}, spk_h_4)(ctx, base, {dst}, {src})",
                H::Pop as usize
            ),
            I::Move { dst, src } => format!(
                "SPK_H(ctx, {}, spk_h_4)(ctx, base, {dst}, {src})",
                H::MoveValue as usize
            ),
            I::ForMap { base: b, target } => {
                branch_to = Some(target);
                format!(
                    "SPK_H(ctx, {}, spk_h_3)(ctx, base, {b})",
                    H::ForMap as usize
                )
            }
            I::GetField { dst, src, field } => format!(
                "SPK_H(ctx, {}, spk_h_5)(ctx, base, {dst}, {src}, {field})",
                H::GetField as usize
            ),
            I::GetIndex { dst, arr, idx }
            | I::GetIndexField { dst, arr, idx, .. }
            | I::GetGlobalIndex {
                dst,
                glob: arr,
                idx,
            }
            | I::GetGlobalIndexField {
                dst,
                glob: arr,
                idx,
                ..
            } => {
                let global = matches!(
                    instr,
                    I::GetGlobalIndex { .. } | I::GetGlobalIndexField { .. }
                );
                let field = match instr {
                    I::GetIndexField { field, .. } | I::GetGlobalIndexField { field, .. } => {
                        i64::from(field)
                    }
                    _ => -1,
                };
                let (iv, byv) = self.index_arg(idx);
                let (arr_r, glob) = if global {
                    (-1, i64::from(arr))
                } else {
                    (i64::from(arr), -1)
                };
                format!(
                    "SPK_H(ctx, {}, spk_h_8)(ctx, base, {dst}, {arr_r}, {glob}, {iv}, {byv}, {field})",
                    H::GetIndex as usize
                )
            }
            I::SetIndex { arr, idx, src } => {
                let (iv, byv) = self.index_arg(idx);
                format!(
                    "SPK_H(ctx, {}, spk_h_6)(ctx, base, {arr}, {iv}, {byv}, {src})",
                    H::SetIndex as usize
                )
            }
            I::SetIndexField {
                arr,
                idx,
                field,
                src,
            }
            | I::SetGlobalIndexField {
                glob: arr,
                idx,
                field,
                src,
            } => {
                let global = matches!(instr, I::SetGlobalIndexField { .. });
                let (iv, byv) = self.index_arg(idx);
                let (arr_r, glob) = if global {
                    (-1, i64::from(arr))
                } else {
                    (i64::from(arr), -1)
                };
                metered = true;
                format!(
                    "SPK_H(ctx, {}, spk_h_9)(ctx, base, {arr_r}, {glob}, {iv}, {byv}, {field}, {src}, fuel + {rest})",
                    H::SetIndexField as usize
                )
            }
            I::CallHost { import, args, dst } => {
                for r in usize::from(args)..self.an.nregs {
                    self.flush(r);
                }
                format!(
                    "SPK_H(ctx, {}, spk_h_5)(ctx, base, {import}, {args}, {dst})",
                    H::CallHost as usize
                )
            }
            _ => return Ok(false),
        };
        let more = branch_to.map(|_| {
            let l = self.label("m");
            self.declare_plain_flag(&l);
            l
        });
        self.emit(&format!("{{ int64_t h_ = {call};"));
        if metered {
            self.check_fault("h_", pc, None);
            self.emit(&format!("fuel = h_ - {rest};"));
        } else {
            self.check_fault("h_", pc, Some(rest));
        }
        if let Some(dst) = plain_result {
            self.def(usize::from(dst), Class::Bool, "(uint8_t)h_");
            self.emit("}");
            return Ok(true);
        }
        if let Some(l) = &more {
            self.emit(&format!("{l} = h_ != 0;"));
        }
        self.emit("}");
        for &(r, _) in &e.defs {
            self.def_mem(usize::from(r));
        }
        self.cover_after(pc);
        if let (Some(target), Some(l)) = (branch_to, more) {
            self.branch(&l, target as usize, pc + 1)?;
        }
        Ok(true)
    }

    /// `arr.push(src)` of a plain value cached as class `k`: in place when
    /// the array is not borrowed, already stores class `k` unboxed and has
    /// room, as `builtins::array_push` does (charging the element to the
    /// allocation budget; the 24 bytes of work charge no fuel unit), else
    /// the helper.
    fn push_fast(
        &mut self,
        pc: usize,
        e: &analysis::Effect,
        arr: Reg,
        src: Reg,
        take: bool,
        k: Class,
    ) -> R<bool> {
        let s = usize::from(src);
        let Some(v) = self.get(s, k) else {
            return Err("push source class".to_string());
        };
        let (kind, size) = (raw_kind(k), raw_size(k));
        self.emit(&format!(
            "{{ uint8_t ok_ = 0; SV* ps_ = (base + {arr}); if (SPK_LIKELY(ps_->tag == {TAG_ARRAY})) {{"
        ));
        self.emit(
            "char* in_ = (char*)ps_->u.p; uint64_t n_ = SPK_LDU64(in_, SPK_L_ARR_LEN); char* m_ = SPK_CTXP(char*, ctx, SPK_OFF_METER);",
        );
        self.emit(&format!(
            "if (SPK_LIKELY((SPK_LD64(in_, SPK_L_ARR_FLAG) == 0) & (SPK_LD8(in_, SPK_L_ARR_TAG) == {kind}) & (n_ < SPK_LDU64(in_, SPK_L_ARR_CAP)) & (n_ < SPK_MAX_ARRAY_LEN) & (SPK_LDU64(m_, SPK_M_HEAP) >= {size}u))) {{"
        ));
        self.emit(&format!(
            "*({}*)(SPK_LDP(in_, SPK_L_ARR_DATA) + n_ * {size}) = {v}; SPK_STU64(in_, SPK_L_ARR_LEN, n_ + 1); SPK_STU64(m_, SPK_M_HEAP, SPK_LDU64(m_, SPK_M_HEAP) - {size}u); ok_ = 1;",
            ctype(k)
        ));
        // The element moved out: the register holds `unit`. A register
        // nothing reads again keeps its old plain bytes instead (no heap
        // value either way, and no exit or drop can tell them apart).
        let dead = !self.an.live(pc + 1, s);
        if take && !dead {
            self.emit(&format!("base[{s}].tag = 0;"));
        }
        self.emit("} }");
        self.emit("if (SPK_UNLIKELY(!ok_)) {");
        let before = self.st[s];
        let ok = self.lean_helper(pc, e)?;
        if !ok {
            return Err("no push helper".to_string());
        }
        self.emit("} }");
        if take {
            // Both paths leave a plain value or `unit` in the slot: a
            // later definition has nothing to drop.
            self.st[s].heap = false;
        } else {
            // The fast path left the slot as it was.
            self.st[s] = before;
        }
        Ok(true)
    }

    /// `arr.push(src)` that moves a value from memory (a struct, an array,
    /// any boxed value) into an array of `Value`s: in place when the array
    /// is not borrowed, has room and keeps its storage kind (it has
    /// elements, or the value is boxed: what `Array::push_fitting`
    /// accepts), charging the slot to the allocation budget as
    /// `builtins::array_push` does. The value's reference moves with it
    /// (no count changes) and the register is left `unit`, as `take`
    /// leaves it; anything else goes through the helper.
    fn push_move(&mut self, pc: usize, e: &analysis::Effect, arr: Reg, src: Reg) -> R<bool> {
        let s = usize::from(src);
        self.flush(usize::from(arr));
        self.emit(&format!(
            "{{ uint8_t ok_ = 0; SV* ps_ = (base + {arr}); SV* pv_ = (base + {s}); if (SPK_LIKELY(ps_->tag == {TAG_ARRAY})) {{"
        ));
        self.emit(
            "char* in_ = (char*)ps_->u.p; uint64_t n_ = SPK_LDU64(in_, SPK_L_ARR_LEN); char* m_ = SPK_CTXP(char*, ctx, SPK_OFF_METER);",
        );
        self.emit(&format!(
            "if (SPK_LIKELY((SPK_LD64(in_, SPK_L_ARR_FLAG) == 0) & (SPK_LD8(in_, SPK_L_ARR_TAG) == {KIND_VALUES}) & ((n_ > 0) | (pv_->tag >= {TAG_FIRST_HEAP})) & (n_ < SPK_LDU64(in_, SPK_L_ARR_CAP)) & (n_ < SPK_MAX_ARRAY_LEN) & (SPK_LDU64(m_, SPK_M_HEAP) >= {SLOT}u))) {{"
        ));
        self.emit(&format!(
            "*(SV*)(SPK_LDP(in_, SPK_L_ARR_DATA) + n_ * {SLOT}) = *pv_; pv_->tag = {TAG_UNIT}; SPK_STU64(in_, SPK_L_ARR_LEN, n_ + 1); SPK_STU64(m_, SPK_M_HEAP, SPK_LDU64(m_, SPK_M_HEAP) - {SLOT}u); ok_ = 1;"
        ));
        self.emit("} }");
        self.emit("if (SPK_UNLIKELY(!ok_)) {");
        let ok = self.lean_helper(pc, e)?;
        if !ok {
            return Err("no push helper".to_string());
        }
        self.emit("} }");
        Ok(true)
    }

    // ---- container accesses ----
    //
    // As in the translator (`translate.rs`, "container accesses in machine
    // code"), every pointer is derived from a slot that holds a strong
    // reference and checked before it is followed: the slot's tag, the
    // array's borrow flag and storage kind, the index against the length,
    // the element's or field's tag. Checked pointers are kept in C locals
    // as facts (see [`Facts`]) and reused until something may invalidate
    // them (`analysis::fact_kills`, a new value in a register they depend
    // on); an inline store's slow path proves its facts again into the
    // same locals, so both paths agree where they join.

    /// The fact key of an array operand.
    fn arr_key(&self, src: ArrSrc) -> ArrKey {
        match src {
            ArrSrc::Reg(r) => ArrKey::Reg(r, self.gens[r]),
            ArrSrc::Global(g) => ArrKey::Global(g),
        }
    }

    /// The fact key of element `arr[idx]`.
    fn elem_key(&self, src: ArrSrc, idx: Reg) -> ElemKey {
        let i = usize::from(idx);
        ElemKey::Index(self.arr_key(src), i, self.gens[i])
    }

    /// Whether a range fact proves that register `idx` (as it is now)
    /// indexes the array at `src` in bounds.
    fn in_range(&self, src: ArrSrc, idx: Reg) -> bool {
        let key = self.arr_key(src);
        let i = usize::from(idx);
        self.facts
            .ranges
            .iter()
            .any(|f| f.arr == key && f.idx == i && f.idx_gen == self.gens[i])
    }

    /// The slot expression of an array operand, `None` for an invalid
    /// global index.
    fn arr_slot(&self, src: ArrSrc) -> Option<String> {
        match src {
            ArrSrc::Global(g) => {
                (usize::from(g) < self.module.globals.len()).then(|| format!("(G + {g})"))
            }
            ArrSrc::Reg(r) => Some(Self::slot(r)),
        }
    }

    /// Declares the C locals of a new fact; returns its id.
    fn new_fact(&mut self, decls: &[(&str, &str)]) -> usize {
        self.fact_ids += 1;
        let id = self.fact_ids;
        for (ty, name) in decls {
            self.fact_decls.push(format!("{ty} f{id}_{name} = 0;"));
        }
        id
    }

    /// Emits the checks of array fact `id` (slot `slot`, storage `kind`,
    /// `write`) and loads its locals.
    fn prove_array(&mut self, id: usize, slot: &str, kind: u8, write: bool, on: &Fail) {
        self.check(&format!("({slot})->tag != {TAG_ARRAY}"), on);
        self.emit(&format!("f{id}_in = (const char*)({slot})->u.p;"));
        // Borrow flag: reads need no exclusive borrow, writes no borrow.
        let flag = if write {
            format!("SPK_LD64(f{id}_in, SPK_L_ARR_FLAG) != 0")
        } else {
            format!("SPK_LD64(f{id}_in, SPK_L_ARR_FLAG) < 0")
        };
        self.check(
            &format!("({flag}) | (SPK_LD8(f{id}_in, SPK_L_ARR_TAG) != {kind})"),
            on,
        );
        self.emit(&format!(
            "f{id}_len = SPK_LDU64(f{id}_in, SPK_L_ARR_LEN); f{id}_data = SPK_LDP(f{id}_in, SPK_L_ARR_DATA);"
        ));
    }

    /// The array fact for `src` with storage `kind` (`write`: not borrowed
    /// at all), checking it unless a fact proves it; `None` for an invalid
    /// global.
    fn fact_array(&mut self, src: ArrSrc, kind: u8, write: bool, on: &Fail) -> Option<usize> {
        let key = self.arr_key(src);
        if let Some(f) = self
            .facts
            .arrs
            .iter()
            .find(|f| f.key == key && f.kind == kind && (f.write || !write))
        {
            return Some(f.id);
        }
        let slot = self.arr_slot(src)?;
        let id = self.new_fact(&[
            ("const char*", "in"),
            ("char*", "data"),
            ("uint64_t", "len"),
        ]);
        self.prove_array(id, &slot, kind, write, on);
        self.facts.arrs.retain(|f| f.key != key);
        self.facts.arrs.push(ArrFact {
            key,
            kind,
            write,
            id,
            src,
        });
        Some(id)
    }

    /// Emits the checks of struct fact `id` at `slot` (`enums`: an enum
    /// value's payload also passes) and loads its locals.
    fn prove_struct(&mut self, id: usize, slot: &str, enums: bool, on: &Fail) {
        self.emit(&format!("f{id}_slot = {slot};"));
        if enums {
            self.check(
                &format!("f{id}_slot->tag != {TAG_STRUCT} && f{id}_slot->tag != {TAG_ENUM}"),
                on,
            );
        } else {
            self.check(&format!("f{id}_slot->tag != {TAG_STRUCT}"), on);
        }
        self.emit(&format!(
            "f{id}_addr = SPK_LDP(f{id}_slot, SPK_L_FAT_ADDR); f{id}_nf = SPK_LDU64(f{id}_slot, SPK_L_FAT_LEN);"
        ));
        if enums {
            self.emit(&format!(
                "f{id}_items = f{id}_addr + (f{id}_slot->tag == {TAG_ENUM} ? SPK_L_EN_PAYLOAD : SPK_L_ST_FIELDS);"
            ));
        } else {
            self.emit(&format!("f{id}_items = f{id}_addr + SPK_L_ST_FIELDS;"));
        }
    }

    /// The slot expression of an element key's struct (after its array
    /// fact `arr` and the bounds check for index `iv`).
    fn new_struct_fact(&mut self, key: ElemKey, slot: &str, enums: bool, on: &Fail) -> usize {
        let id = self.new_fact(&[
            ("SV*", "slot"),
            ("char*", "addr"),
            ("uint64_t", "nf"),
            ("char*", "items"),
        ]);
        self.prove_struct(id, slot, enums, on);
        self.facts.elems.retain(|f| f.key != key);
        self.facts.fields.retain(|f| f.key != key);
        self.facts.elems.push(ElemFact {
            key,
            id,
            proven: 0,
            unique: false,
            enums,
        });
        id
    }

    /// The struct fact of element `arr[idx]` (index value `iv`), checking
    /// the array (`write`), the bounds and the struct unless facts prove
    /// them. `None` for an invalid global.
    fn fact_elem(
        &mut self,
        src: ArrSrc,
        idx: Reg,
        iv: &str,
        write: bool,
        enums: bool,
        on: &Fail,
    ) -> Option<ElemKey> {
        let key = self.elem_key(src, idx);
        let a = self.fact_array(src, KIND_VALUES, write, on)?;
        if self.facts.elems.iter().any(|f| f.key == key) {
            return Some(key);
        }
        if !self.in_range(src, idx) {
            self.check(&format!("(uint64_t){iv} >= f{a}_len"), on);
        }
        let slot = format!("((SV*)f{a}_data + {iv})");
        self.new_struct_fact(key, &slot, enums, on);
        Some(key)
    }

    /// The struct fact of the struct in register `r`.
    fn fact_reg_struct(&mut self, r: usize, enums: bool, on: &Fail) -> ElemKey {
        let key = ElemKey::Reg(r, self.gens[r]);
        if !self.facts.elems.iter().any(|f| f.key == key) {
            self.new_struct_fact(key, &Self::slot(r), enums, on);
        }
        key
    }

    /// The field count the static type says the accessed struct has (0:
    /// unknown).
    fn struct_hint(&self) -> usize {
        usize::from(self.an.struct_fields.get(self.pc).copied().unwrap_or(0))
    }

    /// The address of field `field` of struct fact `key`, checking first
    /// (unless facts prove it) that the struct has that field and, with
    /// `unique`, that nothing else references it.
    fn fact_field_addr(
        &mut self,
        key: ElemKey,
        field: usize,
        unique: bool,
        on: &Fail,
    ) -> R<String> {
        let f = *self
            .facts
            .elems
            .iter()
            .find(|f| f.key == key)
            .ok_or("struct fact")?;
        let id = f.id;
        let mut enums = f.enums;
        if unique && enums {
            // Writes need a struct (then `items` is its fields).
            self.check(&format!("f{id}_slot->tag != {TAG_STRUCT}"), on);
            enums = false;
        }
        let want = (field + 1).max(if enums { 0 } else { self.struct_hint() });
        let need_len = f.proven < want;
        let need_unique = unique && !f.unique;
        let mut bad = Vec::new();
        if need_len {
            bad.push(format!("f{id}_nf < {want}u"));
        }
        if need_unique {
            bad.push(format!(
                "SPK_LD64(f{id}_addr, SPK_L_ST_STRONG) != SPK_L_UNIQUE_STRONG || SPK_LD64(f{id}_addr, SPK_L_ST_WEAK) != SPK_L_UNIQUE_WEAK"
            ));
        }
        if !bad.is_empty() {
            self.check(&bad.join(" || "), on);
        }
        if let Some(e) = self.facts.elems.iter_mut().find(|e| e.key == key) {
            e.enums = enums;
            if need_len {
                e.proven = e.proven.max(want);
            }
            if need_unique {
                e.unique = true;
            }
        }
        Ok(format!("((SV*)(f{id}_items + {}))", 24 * field))
    }

    /// Field `field` (at `a`) of struct fact `key` as class `k`, checking
    /// its tag unless a fact proves it.
    fn fact_load_field(
        &mut self,
        key: ElemKey,
        a: &str,
        field: usize,
        k: Class,
        on: &Fail,
    ) -> String {
        let known = self
            .facts
            .fields
            .iter()
            .any(|f| f.key == key && f.field == field && f.k == k);
        if !known {
            self.check(&format!("{a}->tag != {}", class_tag(k)), on);
            self.facts
                .fields
                .retain(|f| !(f.key == key && f.field == field));
            self.facts.fields.push(FieldFact { key, field, k });
        }
        format!("{a}->u.{}", member(k))
    }

    /// Stores plain `v` of class `k` into field `field` (at `a`) of struct
    /// fact `key`, checking first that the field holds no heap value
    /// unless a fact proves it holds a plain one.
    fn fact_store_field(
        &mut self,
        key: ElemKey,
        a: &str,
        field: usize,
        k: Class,
        v: &str,
        on: &Fail,
    ) {
        let known = self
            .facts
            .fields
            .iter()
            .any(|f| f.key == key && f.field == field);
        if !known {
            self.check(&format!("{a}->tag >= {TAG_FIRST_HEAP}"), on);
        }
        self.emit(&format!("spk_st_{}({a}, {v});", csuf(k)));
        // Afterwards the field holds class `k`; a fact about the same
        // field of another struct survives only if it says the same class
        // (the two may be the same struct).
        self.facts
            .fields
            .retain(|f| !(f.field == field && (f.key == key || f.k != k)));
        self.facts.fields.push(FieldFact { key, field, k });
    }

    /// On an inline store's slow path, after its helper: proves the facts
    /// the fast path ended with again, into the same locals (`fast`; the
    /// array facts of `kept` survive the helper), leaving after the
    /// instruction if one no longer holds. The facts are then `fast`
    /// restricted to what was proven.
    fn reprove(
        &mut self,
        pc: usize,
        kept: &[ArrFact],
        fast: &Facts,
        elem: Option<(ElemKey, &str)>,
    ) {
        let saved = self.raw_fuel.clone();
        let rest = i64::from(self.an.charged_after[pc]) - 1;
        self.raw_fuel = Some(format!("(fuel + {rest})"));
        let on = Fail::Exit(pc + 1);
        let mut arrs = Vec::new();
        for f in &fast.arrs {
            if !kept.iter().any(|k| k.id == f.id) {
                let Some(slot) = self.arr_slot(f.src) else {
                    continue;
                };
                self.prove_array(f.id, &slot, f.kind, f.write, &on);
            }
            arrs.push(*f);
        }
        let mut elems = Vec::new();
        let mut fields = Vec::new();
        if let Some((key, iv)) = elem
            && let Some(ef) = fast.elems.iter().find(|f| f.key == key).copied()
        {
            let slot = match key {
                ElemKey::Reg(r, _) => Self::slot(r),
                ElemKey::Index(ak, _, _) => {
                    let a = arrs.iter().find(|f| f.key == ak).map_or(0, |f| f.id);
                    self.check(&format!("(uint64_t){iv} >= f{a}_len"), &on);
                    format!("((SV*)f{a}_data + {iv})")
                }
            };
            let id = ef.id;
            self.prove_struct(id, &slot, ef.enums, &on);
            let mut bad = Vec::new();
            if ef.proven > 0 {
                bad.push(format!("f{id}_nf < {}u", ef.proven));
            }
            if ef.unique {
                bad.push(format!(
                    "SPK_LD64(f{id}_addr, SPK_L_ST_STRONG) != SPK_L_UNIQUE_STRONG || SPK_LD64(f{id}_addr, SPK_L_ST_WEAK) != SPK_L_UNIQUE_WEAK"
                ));
            }
            if !bad.is_empty() {
                self.check(&bad.join(" || "), &on);
            }
            elems.push(ef);
            // The helper wrote the same field with the same class, and a
            // copy on write copies the other fields: what the fast path
            // knows about the struct's fields holds on both paths.
            fields.extend(fast.fields.iter().filter(|f| f.key == key).copied());
        }
        self.raw_fuel = saved;
        // Lengths stay (no store changes one); nothing opens a write-back
        // sequence where the fast path knew none was open.
        let ranges = fast
            .ranges
            .iter()
            .filter(|r| arrs.iter().any(|a| a.key == r.arr))
            .copied()
            .collect();
        self.facts = Facts {
            arrs,
            elems,
            fields,
            ranges,
            no_critical: fast.no_critical,
            clean: Vec::new(),
        };
    }

    /// A [`Plan::Inline`] instruction.
    #[allow(clippy::too_many_lines)]
    fn inline(&mut self, pc: usize, e: &analysis::Effect) -> R<()> {
        use Instr as I;
        let _ = self.lay.ok_or("inline plan without a container layout")?;
        for &(r, u) in &e.uses {
            if u == Use::Mem {
                self.flush(usize::from(r));
            }
        }
        let instr = self.f.code[pc];
        let exit = Fail::Exit(pc);
        match instr {
            I::GetIndex { dst, arr, idx }
            | I::GetIndexField { dst, arr, idx, .. }
            | I::GetGlobalIndex {
                dst,
                glob: arr,
                idx,
            }
            | I::GetGlobalIndexField {
                dst,
                glob: arr,
                idx,
                ..
            } => {
                let k = def_class(e, dst)?;
                let src = match instr {
                    I::GetGlobalIndex { .. } | I::GetGlobalIndexField { .. } => ArrSrc::Global(arr),
                    _ => ArrSrc::Reg(usize::from(arr)),
                };
                let field = match instr {
                    I::GetIndexField { field, .. } | I::GetGlobalIndexField { field, .. } => {
                        Some(usize::from(field))
                    }
                    _ => None,
                };
                let Some(iv) = self.op(idx, Class::Int) else {
                    return Ok(());
                };
                let v = match field {
                    None => {
                        let Some(a) = self.fact_array(src, raw_kind(k), false, &exit) else {
                            self.force_deopt(pc);
                            return Ok(());
                        };
                        if !self.in_range(src, idx) {
                            self.check(&format!("(uint64_t){iv} >= f{a}_len"), &exit);
                        }
                        format!("*({}*)(f{a}_data + {iv} * {})", ctype(k), raw_size(k))
                    }
                    Some(fi) => {
                        let enums = self.struct_hint() == 0;
                        let Some(key) = self.fact_elem(src, idx, &iv, false, enums, &exit) else {
                            self.force_deopt(pc);
                            return Ok(());
                        };
                        let a = self.fact_field_addr(key, fi, false, &exit)?;
                        self.fact_load_field(key, &a, fi, k, &exit)
                    }
                };
                self.def(usize::from(dst), k, &v);
            }
            I::GetField { dst, src, field } => {
                let k = def_class(e, dst)?;
                let enums = self.struct_hint() == 0;
                let key = self.fact_reg_struct(usize::from(src), enums, &exit);
                let fi = usize::from(field);
                let a = self.fact_field_addr(key, fi, false, &exit)?;
                let v = self.fact_load_field(key, &a, fi, k, &exit);
                self.def(usize::from(dst), k, &v);
            }
            I::ForEach { base, target } => {
                let k = self
                    .an
                    .spec
                    .get(pc)
                    .copied()
                    .flatten()
                    .ok_or("inline loop without an element class")?;
                self.for_each(pc, base, target as usize, k)?;
            }
            I::CallBuiltin1 { dst, src, .. } => {
                let s = Self::slot(usize::from(src));
                self.emit("{");
                self.check(&format!("({s})->tag != {TAG_ARRAY}"), &exit);
                self.emit(&format!("const char* in_ = (const char*)({s})->u.p;"));
                self.check("SPK_LD64(in_, SPK_L_ARR_FLAG) < 0", &exit);
                self.def(
                    usize::from(dst),
                    Class::Int,
                    "(int64_t)SPK_LDU64(in_, SPK_L_ARR_LEN)",
                );
                self.emit("}");
            }
            I::GetTag { dst, src } => {
                let s = Self::slot(usize::from(src));
                self.check(&format!("({s})->tag != {TAG_ENUM}"), &exit);
                self.def(
                    usize::from(dst),
                    Class::Int,
                    &format!("(int64_t)SPK_LD32(SPK_LDP({s}, SPK_L_FAT_ADDR), SPK_L_EN_TAG)"),
                );
            }
            I::SetIndex { arr, idx, src }
            | I::SetIndexField { arr, idx, src, .. }
            | I::SetGlobalIndexField {
                glob: arr,
                idx,
                src,
                ..
            } => {
                let asrc = if matches!(instr, I::SetGlobalIndexField { .. }) {
                    ArrSrc::Global(arr)
                } else {
                    ArrSrc::Reg(usize::from(arr))
                };
                let field = match instr {
                    I::SetIndexField { field, .. } | I::SetGlobalIndexField { field, .. } => {
                        Some(usize::from(field))
                    }
                    _ => None,
                };
                let k = plain_use(e, src)?;
                self.set_elem(pc, e, asrc, idx, field, src, k)?;
            }
            I::SetField { dst, field, src } => {
                let k = plain_use(e, src)?;
                let Some(v) = self.op(src, k) else {
                    return Ok(());
                };
                let r = usize::from(dst);
                let before = self.facts.clone();
                let slow = self.label("S");
                let join = self.label("J");
                let on = Fail::Slow(slow.clone());
                let key = self.fact_reg_struct(r, false, &on);
                let fi = usize::from(field);
                let a = self.fact_field_addr(key, fi, true, &on)?;
                self.fact_store_field(key, &a, fi, k, &v, &on);
                self.emit(&format!("goto {join};"));
                let fast = self.facts.clone();
                // Slow path: the interpreter's handler (copy on write,
                // dropping the old field value, faults).
                self.emit(&format!("{slow}: ;"));
                let saved = self.st.clone();
                self.flush(usize::from(src));
                self.facts = before.clone();
                self.step(pc, e)?;
                self.st = saved;
                self.reprove(pc, &before.arrs, &fast, Some((key, "")));
                self.emit(&format!("{join}: ;"));
            }
            other => return Err(format!("no inline translation for {other:?}")),
        }
        Ok(())
    }

    /// `arr[idx] = src` (`field`: `arr[idx].field = src`) in place, or the
    /// instruction's helper.
    #[allow(clippy::too_many_arguments)]
    fn set_elem(
        &mut self,
        pc: usize,
        e: &analysis::Effect,
        asrc: ArrSrc,
        idx: Reg,
        field: Option<usize>,
        src: Reg,
        k: Class,
    ) -> R<()> {
        let Some(iv) = self.op(idx, Class::Int) else {
            return Ok(());
        };
        let Some(v) = self.op(src, k) else {
            return Ok(());
        };
        if self.arr_slot(asrc).is_none() {
            self.force_deopt(pc);
            return Ok(());
        }
        if field.is_none() {
            // The array's kind and borrow state proven by a fact: only
            // the index can fail, and out of bounds is a fault, raised by
            // the interpreter after an exit (none with a range fact). The
            // store changes no fact (`fact_kills`, covered).
            let key = self.arr_key(asrc);
            let kind = raw_kind(k);
            let a = self
                .facts
                .arrs
                .iter()
                .find(|f| f.key == key && f.kind == kind && f.write)
                .map(|f| f.id);
            if let Some(a) = a {
                if !self.in_range(asrc, idx) {
                    self.check(&format!("(uint64_t){iv} >= f{a}_len"), &Fail::Exit(pc));
                }
                self.emit(&format!(
                    "*({}*)(f{a}_data + {iv} * {}) = {v};",
                    ctype(k),
                    raw_size(k)
                ));
                self.end_critical(pc);
                return Ok(());
            }
        }
        let before = self.facts.clone();
        let slow = self.label("S");
        let join = self.label("J");
        let on = Fail::Slow(slow.clone());
        let key = match field {
            None => {
                let a = self
                    .fact_array(asrc, raw_kind(k), true, &on)
                    .ok_or("array slot")?;
                if !self.in_range(asrc, idx) {
                    self.check(&format!("(uint64_t){iv} >= f{a}_len"), &on);
                }
                self.emit(&format!(
                    "*({}*)(f{a}_data + {iv} * {}) = {v};",
                    ctype(k),
                    raw_size(k)
                ));
                None
            }
            Some(fi) => {
                let key = self
                    .fact_elem(asrc, idx, &iv, true, false, &on)
                    .ok_or("array slot")?;
                let a = self.fact_field_addr(key, fi, true, &on)?;
                self.fact_store_field(key, &a, fi, k, &v, &on);
                Some(key)
            }
        };
        self.emit(&format!("goto {join};"));
        let fast = self.facts.clone();
        // Slow path: the instruction's helper, with the source in memory.
        self.emit(&format!("{slow}: ;"));
        let saved = self.st.clone();
        self.flush(usize::from(src));
        self.facts = before.clone();
        if !self.lean(pc, e)? {
            return Err("no helper for an inline store".to_string());
        }
        self.st = saved;
        // A field store's helper writes one value slot (possibly copying
        // its struct) and never changes an array: array facts survive. A
        // whole-element store may change the array's storage kind (of
        // any array register holding the same array): only the stored
        // array's fact, proven again, survives.
        match key {
            Some(key) => self.reprove(pc, &before.arrs, &fast, Some((key, &iv))),
            None => {
                let ak = self.arr_key(asrc);
                let only = Facts {
                    arrs: fast.arrs.iter().filter(|f| f.key == ak).copied().collect(),
                    ranges: fast.ranges.clone(),
                    no_critical: fast.no_critical,
                    ..Facts::default()
                };
                self.reprove(pc, &[], &only, None);
            }
        }
        self.emit(&format!("{join}: ;"));
        // The helper closes a write-back sequence itself; the fast path
        // does it here (a no-op after the helper).
        self.end_critical(pc);
        Ok(())
    }

    /// One step of `for x in arr` with the index in a local.
    fn for_each(&mut self, pc: usize, base: Reg, target: usize, k: Class) -> R<()> {
        let Some(iv) = self.op(base.wrapping_add(1), Class::Int) else {
            return Ok(());
        };
        let var = usize::from(base) + 2;
        self.flush(var);
        let exit = Fail::Exit(pc);
        let s = Self::slot(usize::from(base));
        let taken = self.label("m");
        self.declare_plain_flag(&taken);
        self.emit("{");
        self.check(&format!("({s})->tag != {TAG_ARRAY}"), &exit);
        self.emit(&format!("const char* in_ = (const char*)({s})->u.p;"));
        self.check("SPK_LD64(in_, SPK_L_ARR_FLAG) < 0", &exit);
        self.emit("uint64_t len_ = SPK_LDU64(in_, SPK_L_ARR_LEN);");
        self.emit("int64_t nidx_;");
        self.emit(&format!(
            "if ((uint64_t){iv} >= len_) {{ {taken} = 0; nidx_ = {iv}; }} else {{"
        ));
        self.check(
            &format!("SPK_LD8(in_, SPK_L_ARR_TAG) != {}", raw_kind(k)),
            &exit,
        );
        self.emit("char* data_ = SPK_LDP(in_, SPK_L_ARR_DATA);");
        self.emit(&format!(
            "{} el_ = *({}*)(data_ + {iv} * {});",
            ctype(k),
            ctype(k),
            raw_size(k)
        ));
        let st = self.st[var];
        if st.k.is_none() && st.heap {
            self.drop_check(&Self::slot(var));
        }
        self.emit(&format!("spk_st_{}({}, el_);", csuf(k), Self::slot(var)));
        self.emit(&format!("{taken} = 1; nidx_ = spk_add({iv}, 1); }}"));
        self.def(usize::from(base) + 1, Class::Int, "nidx_");
        self.emit("}");
        self.def_mem(var);
        self.branch(&taken, pc + 1, target)
    }

    /// The fast path of a `ForEach` the step helper runs (an array of
    /// `Value`s: structs, arrays, strings, ...), opening a block whose
    /// `else` the caller fills with the helper call. Inline when the array
    /// is a `Value` array nobody borrows mutably and the element is plain
    /// or an array or struct (its strong count raised), and the loop
    /// variable's old value is plain or an array or struct someone else
    /// still references (its count lowered): what `vm::for_each` does,
    /// with the same reference counts after it. The step helper charges
    /// no fuel for `ForEach`, so the fast path charges none either; it
    /// sets the scratch word the branch after the helper reads.
    fn for_each_values(&mut self, base: Reg) {
        let b = usize::from(base);
        let (a, i, v) = (b, b + 1, b + 2);
        self.emit(&format!(
            "{{ SV* a_ = (base + {a}); SV* x_ = (base + {i}); SV* v_ = (base + {v}); uint8_t fe_ = 0;"
        ));
        self.emit(&format!(
            "if (SPK_LIKELY((a_->tag == {TAG_ARRAY}) & (x_->tag == {TAG_INT}))) {{ const char* in_ = (const char*)a_->u.p;"
        ));
        self.emit(&format!(
            "if (SPK_LIKELY((SPK_LD64(in_, SPK_L_ARR_FLAG) >= 0) & (SPK_LD8(in_, SPK_L_ARR_TAG) == {KIND_VALUES}))) {{"
        ));
        self.emit("uint64_t len_ = SPK_LDU64(in_, SPK_L_ARR_LEN); int64_t i_ = x_->u.i;");
        self.emit(
            "if ((uint64_t)i_ >= len_) { SPK_CTXU(ctx, SPK_OFF_SCRATCH) = 1; fe_ = 1; } else {",
        );
        self.emit(&format!(
            "const SV* el_ = (const SV*)(SPK_LDP(in_, SPK_L_ARR_DATA) + i_ * {SLOT});"
        ));
        // The new element: plain, or an array or struct to count.
        self.emit(&format!(
            "char* np_ = el_->tag == {TAG_ARRAY} ? (char*)el_->u.p : el_->tag == {TAG_STRUCT} ? SPK_LDP(el_, SPK_L_FAT_ADDR) : 0; int32_t no_ = el_->tag == {TAG_ARRAY} ? SPK_L_ARR_STRONG : SPK_L_ST_STRONG;"
        ));
        self.emit(&format!(
            "uint8_t ok_ = np_ != 0 ? SPK_LDU64(np_, no_) < (UINT64_MAX >> 1) : el_->tag < {TAG_FIRST_HEAP};"
        ));
        // The old value: plain, or an array or struct still shared.
        self.emit(&format!(
            "char* op_ = v_->tag == {TAG_ARRAY} ? (char*)v_->u.p : v_->tag == {TAG_STRUCT} ? SPK_LDP(v_, SPK_L_FAT_ADDR) : 0; int32_t oo_ = v_->tag == {TAG_ARRAY} ? SPK_L_ARR_STRONG : SPK_L_ST_STRONG;"
        ));
        self.emit(&format!(
            "ok_ &= op_ != 0 ? SPK_LDU64(op_, oo_) > (uint64_t)SPK_L_UNIQUE_STRONG : v_->tag < {TAG_FIRST_HEAP};"
        ));
        self.emit("if (SPK_LIKELY(ok_)) {");
        self.emit("if (np_ != 0) SPK_STU64(np_, no_, SPK_LDU64(np_, no_) + 1);");
        self.emit("if (op_ != 0) SPK_STU64(op_, oo_, SPK_LDU64(op_, oo_) - 1);");
        self.emit("*v_ = *el_; x_->u.i = i_ + 1; SPK_CTXU(ctx, SPK_OFF_SCRATCH) = 0; fe_ = 1; }");
        self.emit("} } }");
        self.emit("if (SPK_UNLIKELY(!fe_)) {");
    }

    /// Declares a flag at the current point (function-scope C label
    /// targets may jump past it, so it is declared before any brace).
    fn declare_plain_flag(&mut self, name: &str) {
        self.emit(&format!("uint8_t {name} = 0;"));
    }

    // ---- calls and returns ----

    /// The register states after a call that returned normally.
    fn after_call(
        &mut self,
        args: Reg,
        dst: Reg,
        ret_k: Option<Class>,
        res: Option<&str>,
        heap_free: Option<&[bool]>,
    ) {
        for r in usize::from(args)..self.an.nregs {
            self.def_mem(r);
            if let Some(pre) = heap_free {
                let h = pre.get(r - usize::from(args)).copied().unwrap_or(true);
                self.st[r].heap = h;
            }
        }
        match (ret_k, res) {
            (Some(k), Some(v)) => self.def(usize::from(dst), k, v),
            _ => self.def_mem(usize::from(dst)),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn call(&mut self, pc: usize, func: u16, args: Reg, dst: Reg) -> R<()> {
        let callee = self
            .module
            .functions
            .get(usize::from(func))
            .ok_or("invalid call")?;
        if u32::from(args) > self.f.num_regs || usize::from(dst) >= self.an.nregs {
            return Err("call window outside the frame".to_string());
        }
        let native = self
            .names
            .compiled
            .get(usize::from(func))
            .copied()
            .unwrap_or(false);
        let mut argv = Vec::new();
        for (i, ty) in callee.params.iter().enumerate() {
            let r = args + i as Reg;
            match Class::of(ty) {
                Some(k) => {
                    let Some(v) = self.op(r, k) else {
                        return Ok(());
                    };
                    argv.push(v);
                }
                None => self.flush(usize::from(r)),
            }
        }
        self.limit_dirty(pc);
        self.guard_soft("depth <= 0", pc, ctx::SOFT_LIMIT);
        let ret_k = Class::of(&callee.ret);
        let heap_free: Option<Vec<bool>> = self
            .names
            .heap_free
            .get(usize::from(func))
            .copied()
            .unwrap_or(false)
            .then(|| {
                (usize::from(args)..self.an.nregs)
                    .map(|r| self.st[r].heap)
                    .collect()
            });
        // What the unwind path writes back (live dirty registers after the
        // call, except its result).
        let ustore: Vec<usize> = (0..self.an.nregs)
            .filter(|&r| {
                r != usize::from(dst)
                    && self.st[r].k.is_some()
                    && self.st[r].dirty
                    && self.an.live(pc + 1, r)
            })
            .collect();
        // After a caught panic the callers leave at once (`jit::enter`
        // resumes it); otherwise this frame becomes an interpreter frame
        // that resumes after the call.
        let mut unwind = format!(
            "{{ if (SPK_CTX8(ctx, SPK_OFF_PANICKED)) return {}; ",
            self.fail_ret
        );
        for &r in &ustore {
            let c = self.store_code(r);
            unwind.push_str(&c);
            unwind.push(' ');
        }
        let _ = write!(
            unwind,
            "SPK_H(ctx, {}, spk_h_push)(ctx, {}, {}, base, {}); return {}; }}",
            H::PushFrame as usize,
            self.fidx,
            pc + 1,
            dst,
            self.fail_ret
        );
        if native {
            let mut cargs = format!("ctx, base + {args}, fuel, depth - 1, 0");
            if has_retp(callee) {
                let _ = write!(cargs, ", base + {dst}");
            }
            for a in &argv {
                let _ = write!(cargs, ", {a}");
            }
            // The clean-entry variant when no slot of the callee's frame
            // can hold a stale heap value (see `Names::clean`): the slots
            // in this frame are known, the ones above it are clean.
            let a = usize::from(args);
            let clean = self
                .names
                .clean
                .get(usize::from(func))
                .copied()
                .unwrap_or(false)
                && (a..(a + callee.num_regs as usize).min(self.an.nregs)).all(|r| {
                    let heap_param = callee
                        .params
                        .get(r - a)
                        .is_some_and(|ty| Class::of(ty).is_none());
                    heap_param || !self.st[r].heap
                });
            let callee_name = format!(
                "{}_{}{}",
                self.names.prefix,
                func,
                if clean { "c" } else { "" }
            );
            match ret_k {
                Some(k) => {
                    self.emit(&format!("{{ spk_r{} c_ = {callee_name}({cargs});", csuf(k)));
                    self.emit(&format!("if (SPK_UNLIKELY(c_.fuel < 0)) {unwind}"));
                    self.emit("fuel = c_.fuel;");
                    self.after_call(args, dst, ret_k, Some("c_.v"), heap_free.as_deref());
                    self.emit("}");
                }
                None => {
                    self.emit(&format!("{{ int64_t c_ = {callee_name}({cargs});"));
                    self.emit(&format!("if (SPK_UNLIKELY(c_ < 0)) {unwind}"));
                    self.emit("fuel = c_;");
                    self.emit("}");
                    self.after_call(args, dst, None, None, heap_free.as_deref());
                }
            }
        } else {
            // No C for the callee: the interpreter runs it nested.
            for (i, ty) in callee.params.iter().enumerate() {
                if Class::of(ty).is_some() {
                    self.flush(usize::from(args) + i);
                }
            }
            let no_code = self.exit_code(pc, Some(ctx::SOFT_NO_CODE));
            self.emit(&format!(
                "{{ int64_t c_ = SPK_H(ctx, {}, spk_h_7)(ctx, base, {func}, {args}, {dst}, fuel, depth);",
                H::CallInterp as usize
            ));
            self.emit(&format!("if (SPK_UNLIKELY(c_ == -2)) {no_code}"));
            self.emit(&format!("if (SPK_UNLIKELY(c_ < 0)) {unwind}"));
            self.emit("fuel = c_;");
            self.emit("}");
            self.after_call(args, dst, None, None, heap_free.as_deref());
            if let Some(k) = ret_k {
                // The result is in the register file: load it (a tag
                // mismatch leaves after the call, its segment not charged).
                let saved_raw = self.raw_fuel.replace("fuel".to_string());
                self.pc = pc + 1;
                let got = self.get(usize::from(dst), k);
                self.pc = pc;
                self.raw_fuel = saved_raw;
                got.ok_or("call result class")?;
            }
        }
        Ok(())
    }

    /// Releases the returning frame's registers `keep..nregs` (the
    /// interpreter's clear on return): through the helper, but only if a
    /// slot that may hold a heap value does, tested at once when there
    /// are few such slots. `fail` is what returns the helper's failure
    /// `h_`.
    fn release(&mut self, keep: i64, nregs: i64, fail: &str) {
        let start = usize::try_from(keep).unwrap_or(0);
        let end = usize::try_from(nregs).unwrap_or(0).min(self.st.len());
        let may: Vec<usize> = (start..end).filter(|&r| self.st[r].heap).collect();
        if may.is_empty() {
            return;
        }
        let call = format!(
            "{{ int64_t h_ = SPK_H(ctx, {}, spk_h_4)(ctx, base, {keep}, {nregs}); if (SPK_UNLIKELY(h_ < 0)) return {fail}; }}",
            H::Release as usize
        );
        if may.len() > MAX_ENTRY_DROPS {
            self.emit(&call);
            return;
        }
        if self.lay.is_some() && may.len() <= INLINE_RELEASE {
            // Per slot: an array or struct someone else still references
            // only loses this reference (`Rc::drop` with a strong count
            // above its unique value frees nothing); anything else drops
            // through the helper.
            for r in may {
                self.emit(&format!(
                    "if (SPK_UNLIKELY(base[{r}].tag >= {TAG_FIRST_HEAP})) {{ SV* s_ = (base + {r}); char* p_ = s_->tag == {TAG_ARRAY} ? (char*)s_->u.p : s_->tag == {TAG_STRUCT} ? SPK_LDP(s_, SPK_L_FAT_ADDR) : 0; int32_t c_off_ = s_->tag == {TAG_ARRAY} ? SPK_L_ARR_STRONG : SPK_L_ST_STRONG; uint64_t c_; if (SPK_LIKELY(p_ != 0) && (c_ = SPK_LDU64(p_, c_off_)) > (uint64_t)SPK_L_UNIQUE_STRONG) {{ SPK_STU64(p_, c_off_, c_ - 1); s_->tag = {TAG_UNIT}; }} else if (SPK_H(ctx, {}, spk_h_drop)(ctx, s_) < 0) {{ int64_t h_ = -1; return {fail}; }} }}",
                    H::DropSlot as usize
                ));
            }
            return;
        }
        let tags: Vec<String> = may.iter().map(|r| format!("base[{r}].tag")).collect();
        self.emit(&format!(
            "if (SPK_UNLIKELY(({}) & {TAG_FIRST_HEAP})) {call}",
            tags.join(" | ")
        ));
    }

    fn ret(&mut self, pc: usize, src: Option<Reg>) -> R<()> {
        let keep = i64::from(self.f.keep_receiver);
        let nregs = i64::from(self.f.num_regs);
        let clear = self.f.clear_on_return;
        if self.f.keep_receiver {
            self.flush(0);
        }
        match (self.ret, src) {
            (Some(k), Some(s)) => {
                let Some(v) = self.op(s, k) else {
                    return Ok(());
                };
                if clear {
                    self.release(keep, nregs, &format!("(spk_r{}){{h_}}", csuf(k)));
                }
                self.emit(&format!("return (spk_r{}){{fuel, {v}}};", csuf(k)));
            }
            (Some(_), None) => self.force_deopt(pc),
            (None, Some(s)) => {
                self.flush(usize::from(s));
                let (a, b) = if clear { (keep, nregs) } else { (0, 0) };
                self.emit(&format!(
                    "{{ int64_t h_ = SPK_H(ctx, {}, spk_h_ret)(ctx, base, {s}, retp, {a}, {b}); return h_ < 0 ? h_ : fuel; }}",
                    H::RetMem as usize
                ));
            }
            (None, None) => {
                if clear {
                    self.release(keep, nregs, "h_");
                }
                self.drop_check("retp");
                self.emit(&format!("retp->tag = {TAG_UNIT};"));
                self.emit("return fuel;");
            }
        }
        self.dead = true;
        Ok(())
    }
}

/// The class a plan defines register `r` as.
/// The plain class instruction effect `e` reads register `r` as (the
/// source of an inline store).
fn plain_use(e: &analysis::Effect, r: Reg) -> R<Class> {
    e.uses
        .iter()
        .find_map(|&(x, u)| match u {
            Use::Plain(k) if x == r => Some(k),
            _ => None,
        })
        .ok_or_else(|| "inline store without a plain source".to_string())
}

fn def_class(e: &analysis::Effect, r: Reg) -> R<Class> {
    e.defs
        .iter()
        .find_map(|&(x, d)| match d {
            analysis::Def::Plain(k) if x == r => Some(k),
            _ => None,
        })
        .ok_or_else(|| "inline plan without a plain result".to_string())
}

/// Component names of a vector class.
fn comps(k: Class) -> &'static [&'static str] {
    match k {
        Class::Vec2 => &["x", "y"],
        Class::Vec3 => &["x", "y", "z"],
        Class::Quat => &["x", "y", "z", "w"],
        _ => &[],
    }
}

fn width(k: Class) -> usize {
    k.width()
}

/// A plain constant's class and C expression.
fn const_expr(c: &Value) -> Option<(Class, String)> {
    Some(match c {
        Value::Bool(x) => (Class::Bool, u8::from(*x).to_string()),
        Value::Int(x) => (Class::Int, i64_lit(*x)),
        #[allow(clippy::cast_possible_wrap)]
        Value::Entity(x) => (Class::Entity, i64_lit(*x as i64)),
        Value::Float(x) => (Class::Float, f64_lit(*x)),
        Value::Vec2(v) => (
            Class::Vec2,
            format!("(spk_v2){{{}, {}}}", f32_lit(v.x), f32_lit(v.y)),
        ),
        Value::Vec3(v) => (
            Class::Vec3,
            format!(
                "(spk_v3){{{}, {}, {}}}",
                f32_lit(v.x),
                f32_lit(v.y),
                f32_lit(v.z)
            ),
        ),
        Value::Quat(q) => (
            Class::Quat,
            format!(
                "(spk_q){{{}, {}, {}, {}}}",
                f32_lit(q.x),
                f32_lit(q.y),
                f32_lit(q.z),
                f32_lit(q.w)
            ),
        ),
        _ => return None,
    })
}
