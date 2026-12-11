
/* The layout this library was generated for (checked again at load). */
typedef char spk_check_slot[(sizeof(SV) == SPK_SLOT) ? 1 : -1];
typedef char spk_check_payload[(offsetof(SV, u) == SPK_PAYLOAD) ? 1 : -1];

/* Records a side exit before `pc` (the interpreter resumes there). */
static SPK_COLD void spk_exit(char* ctx, SV* base, uint32_t pc, int64_t fuel, uint32_t func, uint32_t kind) {
    SPK_CTX32(ctx, SPK_OFF_EXIT_PC) = pc;
    SPK_CTX32(ctx, SPK_OFF_EXIT_KIND) = kind;
    SPK_CTXP(SV*, ctx, SPK_OFF_EXIT_BASE) = base;
    SPK_CTXI(ctx, SPK_OFF_EXIT_FUEL) = fuel;
    SPK_CTX32(ctx, SPK_OFF_EXIT_FUNC) = func;
}

/* Drops the heap values in slots `rs[0..n]` (stale values at a function's
   entry, rare: out of line, so that small functions stay small enough to
   inline). -1 if a drop failed. */
static SPK_COLD int spk_drop_slots(char* ctx, SV* base, const uint16_t* rs, int n) {
    const uintptr_t* const spk_h_tbl = SPK_CTXP(const uintptr_t*, ctx, SPK_OFF_HELPERS);
    for (int i = 0; i < n; i++) {
        SV* s = base + rs[i];
        if (s->tag >= SPK_TAG_FIRST_HEAP && SPK_H(ctx, SPK_H_DROP, spk_h_drop)(ctx, s) < 0) return -1;
    }
    return 0;
}

/* Records the fault a helper reported, past instruction `pc - 1`. */
static SPK_COLD void spk_fault(char* ctx, SV* base, uint32_t pc, uint32_t func) {
    SPK_CTX32(ctx, SPK_OFF_EXIT_PC) = pc;
    SPK_CTX32(ctx, SPK_OFF_EXIT_KIND) = SPK_EXIT_FAULT;
    SPK_CTXP(SV*, ctx, SPK_OFF_EXIT_BASE) = base;
    SPK_CTX32(ctx, SPK_OFF_EXIT_FUNC) = func;
}

