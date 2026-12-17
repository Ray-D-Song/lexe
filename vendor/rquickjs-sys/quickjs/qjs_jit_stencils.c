/*
 * Copy-and-Patch JIT Stencils for QuickJS-NG (x86_64, Clang 21 preserve_none + musttail).
 * Compiled AOT by scripts/gen_stencils.py -> qjs_stencils_x86_64.h.
 */
#include "qjs_jit_abi.h"

#define STENCIL_CC    __attribute__((preserve_none))
#define ALWAYS_INLINE __attribute__((always_inline)) static inline
#define LIKELY(x)   __builtin_expect(!!(x), 1)
#define UNLIKELY(x) __builtin_expect(!!(x), 0)
#define MUSTTAIL    __attribute__((musttail))

extern int64_t STENCIL_CC _QJS_NEXT(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool);
extern int64_t STENCIL_CC _QJS_TARGET(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool);

extern char _QJS_IMM32_0[];
extern char _QJS_IMM32_1[];
extern char _QJS_IMM64_0[];
extern char _QJS_IMM64_1[];
extern char _QJS_HELPER_0[];
extern char _QJS_HELPER_1[];

static inline int32_t imm32_0(void) { return (int32_t)(uintptr_t)_QJS_IMM32_0; }
static inline int32_t imm32_1(void) { return (int32_t)(uintptr_t)_QJS_IMM32_1; }

static inline uintptr_t sym64(void *sym) {
    uintptr_t r;
    __asm__("movabs %1, %0" : "=r"(r) : "i"(sym));
    return r;
}

#define IMM64_0()   sym64(_QJS_IMM64_0)
#define IMM64_1()   sym64(_QJS_IMM64_1)
#define HELPER_0(T) ((T)sym64(_QJS_HELPER_0))
#define HELPER_1(T) ((T)sym64(_QJS_HELPER_1))

#define NEXT()      MUSTTAIL return _QJS_NEXT(ctx, sf, sp, vars, args, cpool)
#define TARGET()    MUSTTAIL return _QJS_TARGET(ctx, sf, sp, vars, args, cpool)

#define SF_CUR_SP(sf)       (*(QjsJitVal **)((uint8_t *)(sf) + QJS_OFF_SF_CUR_SP))
#define SF_JIT_RET(sf)      (*(QjsJitVal *)((uint8_t *)(sf) + QJS_OFF_SF_JIT_RET))
#define SF_JIT_THIS(sf)     (*(QjsJitVal *)((uint8_t *)(sf) + QJS_OFF_SF_JIT_THIS))
#define SF_JIT_VREFS(sf)    (*(void ***)((uint8_t *)(sf) + QJS_OFF_SF_JIT_VREFS))
#define VR_PVALUE(vr)       (*(QjsJitVal **)((uint8_t *)(vr) + QJS_OFF_VR_PVALUE))

#define OBJ_FLAGS2(p)       (*(uint8_t *)((uint8_t *)(p) + QJS_OFF_OBJ_FLAGS2))
#define OBJ_CLASS_ID(p)     (*(uint16_t *)((uint8_t *)(p) + QJS_OFF_OBJ_CLASS_ID))
#define OBJ_SHAPE(p)        (*(void **)((uint8_t *)(p) + QJS_OFF_OBJ_SHAPE))
#define OBJ_PROP(p)         (*(QjsJitVal **)((uint8_t *)(p) + QJS_OFF_OBJ_PROP))
#define OBJ_ARRAY_PTR(p)    (*(void **)((uint8_t *)(p) + QJS_OFF_OBJ_ARRAY_PTR))
#define OBJ_ARRAY_COUNT(p)  (*(uint32_t *)((uint8_t *)(p) + QJS_OFF_OBJ_ARRAY_COUNT))
#define SHAPE_ID(sh)        (*(uint64_t *)((uint8_t *)(sh) + QJS_OFF_SHAPE_ID))

typedef void (*FreeValFn)(void *ctx, QjsJitVal v);
typedef int (*BinarySlowFn)(void *ctx, void *sf, QjsJitVal *sp, uint32_t pc_off);
typedef int (*UnarySlowFn)(void *ctx, void *sf, QjsJitVal *sp, uint32_t pc_off);
typedef int (*ToBoolSlowFn)(void *ctx, QjsJitVal v);
typedef int (*FieldSlowFn)(void *ctx, void *sf, QjsJitVal *sp, QjsJitIc *ic);
typedef int (*CallHelperFn)(void *ctx, void *sf, QjsJitVal *sp, uint32_t argc, uint32_t pc_off);
typedef int (*GetVarFn)(void *ctx, void *sf, QjsJitVal *sp, uint32_t atom, uint32_t pc_off);
typedef int (*NewObjFn)(void *ctx, QjsJitVal *sp);
typedef int (*PollIntFn)(void *ctx);

ALWAYS_INLINE void dup_val_inline(QjsJitVal v) {
    if (v.tag < 0) {
        (*(int32_t *)v.u.ptr)++;
    }
}

ALWAYS_INLINE void free_val_inline(void *ctx, QjsJitVal v, FreeValFn slow_free) {
    if (v.tag < 0) {
        int32_t *rc = (int32_t *)v.u.ptr;
        if (UNLIKELY(--(*rc) <= 0)) {
            slow_free(ctx, v);
        }
    }
}

/* ==================== Trampoline (SysV -> preserve_none) ==================== */

int64_t qjs_jit_trampoline(void *entry, void *ctx, void *sf,
                           QjsJitVal *sp, QjsJitVal *vars,
                           QjsJitVal *args, QjsJitVal *cpool) {
    typedef int64_t (STENCIL_CC *EntryFn)(void *, void *, QjsJitVal *, QjsJitVal *, QjsJitVal *, QjsJitVal *);
    return ((EntryFn)entry)(ctx, sf, sp, vars, args, cpool);
}

/* ==================== Bailout & Return ==================== */

int64_t STENCIL_CC stencil_bailout(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_return(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    SF_JIT_RET(sf) = sp[-1];
    SF_CUR_SP(sf) = sp - 1;
    return 0;
}

int64_t STENCIL_CC stencil_return_undef(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v;
    v.u.int32 = 0;
    v.tag = QJS_TAG_UNDEFINED;
    SF_JIT_RET(sf) = v;
    SF_CUR_SP(sf) = sp;
    return 0;
}

/* ==================== Locals / Args / Constants / Stack ==================== */

int64_t STENCIL_CC stencil_push_i32(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    sp[0].u.int32 = imm32_0();
    sp[0].tag = QJS_TAG_INT;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_push_special(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    sp[0].u.int32 = imm32_0();
    sp[0].tag = (int64_t)imm32_1();
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_push_const(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = cpool[(uint32_t)imm32_0()];
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_get_loc0_loc1(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v0 = vars[0];
    QjsJitVal v1 = vars[1];
    dup_val_inline(v0);
    dup_val_inline(v1);
    sp[0] = v0;
    sp[1] = v1;
    sp += 2;
    NEXT();
}

int64_t STENCIL_CC stencil_set_loc_uninit(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal old = vars[idx];
    vars[idx].u.int32 = 0;
    vars[idx].tag = 4; /* JS_TAG_UNINITIALIZED */
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_get_loc_check(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = vars[(uint32_t)imm32_0()];
    if (UNLIKELY(v.tag == 4)) {
        SF_CUR_SP(sf) = sp;
        return (int64_t)(uint32_t)imm32_1() + 1;
    }
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_put_loc_check(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal old = vars[idx];
    if (UNLIKELY(old.tag == 4)) {
        SF_CUR_SP(sf) = sp;
        return (int64_t)(uint32_t)imm32_1() + 1;
    }
    vars[idx] = sp[-1];
    sp--;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_get_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = vars[(uint32_t)imm32_0()];
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_put_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal old = vars[idx];
    vars[idx] = sp[-1];
    sp--;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_set_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal v = sp[-1];
    QjsJitVal old = vars[idx];
    dup_val_inline(v);
    vars[idx] = v;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_get_arg(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = args[(uint32_t)imm32_0()];
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_put_arg(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal old = args[idx];
    args[idx] = sp[-1];
    sp--;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_set_arg(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    QjsJitVal v = sp[-1];
    QjsJitVal old = args[idx];
    dup_val_inline(v);
    args[idx] = v;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_dup(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_drop(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    sp--;
    free_val_inline(ctx, v, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_swap(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal t = sp[-1];
    sp[-1] = sp[-2];
    sp[-2] = t;
    NEXT();
}

int64_t STENCIL_CC stencil_nip(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal old = sp[-2];
    sp[-2] = sp[-1];
    sp--;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_insert2(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal top = sp[-1];
    sp[0] = top;
    sp[-1] = sp[-2];
    dup_val_inline(top);
    sp[-2] = top;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_insert3(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal top = sp[-1];
    sp[0] = top;
    sp[-1] = sp[-2];
    sp[-2] = sp[-3];
    dup_val_inline(top);
    sp[-3] = top;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_perm3(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal tmp = sp[-2];
    sp[-2] = sp[-3];
    sp[-3] = tmp;
    NEXT();
}

int64_t STENCIL_CC stencil_rot3l(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal tmp = sp[-3];
    sp[-3] = sp[-2];
    sp[-2] = sp[-1];
    sp[-1] = tmp;
    NEXT();
}

int64_t STENCIL_CC stencil_dup1(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-2];
    sp[0] = sp[-1];
    dup_val_inline(v);
    sp[-1] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_dup2(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v0 = sp[-2];
    QjsJitVal v1 = sp[-1];
    dup_val_inline(v0);
    dup_val_inline(v1);
    sp[0] = v0;
    sp[1] = v1;
    sp += 2;
    NEXT();
}

int64_t STENCIL_CC stencil_set_var_ref(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    void *vr = SF_JIT_VREFS(sf)[(uint32_t)imm32_0()];
    QjsJitVal *slot = VR_PVALUE(vr);
    QjsJitVal v = sp[-1];
    QjsJitVal old = *slot;
    dup_val_inline(v);
    *slot = v;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_put_var(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (UNLIKELY(HELPER_0(GetVarFn)(ctx, sf, sp, (uint32_t)imm32_0(), (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - 1;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_object(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (UNLIKELY(HELPER_0(NewObjFn)(ctx, sp) < 0)) {
        SF_CUR_SP(sf) = sp;
        return -1;
    }
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_to_propkey(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t = sp[-1].tag;
    if (LIKELY(t == QJS_TAG_INT || t == QJS_TAG_STRING || t == QJS_TAG_SYMBOL)) {
        NEXT();
    }
    if (UNLIKELY(HELPER_0(UnarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp;
        return -1;
    }
    NEXT();
}

int64_t STENCIL_CC stencil_to_propkey2(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t_obj = sp[-2].tag;
    int64_t t_key = sp[-1].tag;
    if (LIKELY(t_obj != QJS_TAG_UNDEFINED && t_obj != QJS_TAG_NULL &&
               (t_key == QJS_TAG_INT || t_key == QJS_TAG_STRING || t_key == QJS_TAG_SYMBOL))) {
        NEXT();
    }
    if (UNLIKELY(HELPER_0(UnarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp;
        return -1;
    }
    NEXT();
}

int64_t STENCIL_CC stencil_instanceof(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_typeof(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    HELPER_0(UnarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0());
    NEXT();
}

/* ==================== Arithmetic & Bitwise ==================== */

int64_t STENCIL_CC stencil_add(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        int32_t res;
        if (LIKELY(!__builtin_add_overflow(sp[-2].u.int32, sp[-1].u.int32, &res))) {
            sp[-2].u.int32 = res;
            sp--;
            NEXT();
        }
        sp[-2].u.float64 = (double)sp[-2].u.int32 + (double)sp[-1].u.int32;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) &&
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) {
        double a = (t1 == QJS_TAG_INT) ? (double)sp[-2].u.int32 : sp[-2].u.float64;
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64;
        sp[-2].u.float64 = a + b;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_sub(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        int32_t res;
        if (LIKELY(!__builtin_sub_overflow(sp[-2].u.int32, sp[-1].u.int32, &res))) {
            sp[-2].u.int32 = res;
            sp--;
            NEXT();
        }
        sp[-2].u.float64 = (double)sp[-2].u.int32 - (double)sp[-1].u.int32;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) &&
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) {
        double a = (t1 == QJS_TAG_INT) ? (double)sp[-2].u.int32 : sp[-2].u.float64;
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64;
        sp[-2].u.float64 = a - b;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_mul(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        int32_t a = sp[-2].u.int32, b = sp[-1].u.int32, res;
        if (LIKELY(!__builtin_mul_overflow(a, b, &res) && (res != 0 || (a >= 0 && b >= 0)))) {
            sp[-2].u.int32 = res;
            sp--;
            NEXT();
        }
        sp[-2].u.float64 = (double)a * (double)b;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) &&
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) {
        double a = (t1 == QJS_TAG_INT) ? (double)sp[-2].u.int32 : sp[-2].u.float64;
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64;
        sp[-2].u.float64 = a * b;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_div(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) &&
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) {
        double a = (t1 == QJS_TAG_INT) ? (double)sp[-2].u.int32 : sp[-2].u.float64;
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64;
        sp[-2].u.float64 = a / b;
        sp[-2].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_mod(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY((sp[-2].tag | sp[-1].tag) == 0)) {
        int32_t a = sp[-2].u.int32, b = sp[-1].u.int32;
        if (LIKELY(b > 0 && a >= 0)) {
            sp[-2].u.int32 = a % b;
            sp--;
            NEXT();
        }
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

#define DEF_BIT_BINOP(name, expr) \
int64_t STENCIL_CC stencil_##name(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) { \
    if (LIKELY((sp[-2].tag | sp[-1].tag) == 0)) { \
        int32_t a = sp[-2].u.int32, b = sp[-1].u.int32; \
        sp[-2].u.int32 = (int32_t)(expr); \
        sp--; \
        NEXT(); \
    } \
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) { \
        SF_CUR_SP(sf) = sp - 2; \
        return -1; \
    } \
    sp--; \
    NEXT(); \
}

DEF_BIT_BINOP(shl, (uint32_t)a << (b & 31))
DEF_BIT_BINOP(sar, a >> (b & 31))
DEF_BIT_BINOP(and, a & b)
DEF_BIT_BINOP(or,  a | b)
DEF_BIT_BINOP(xor, a ^ b)

int64_t STENCIL_CC stencil_shr(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY((sp[-2].tag | sp[-1].tag) == 0)) {
        uint32_t r = (uint32_t)sp[-2].u.int32 >> (sp[-1].u.int32 & 31);
        if (LIKELY(r <= 0x7fffffffu)) {
            sp[-2].u.int32 = (int32_t)r;
        } else {
            sp[-2].u.float64 = (double)r;
            sp[-2].tag = QJS_TAG_FLOAT64;
        }
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_inc_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    if (LIKELY(vars[idx].tag == QJS_TAG_INT)) {
        int32_t res;
        if (LIKELY(!__builtin_add_overflow(vars[idx].u.int32, 1, &res))) {
            vars[idx].u.int32 = res;
            NEXT();
        }
        /* INT32_MAX + 1 = 2147483648.0 = 0x41e0000000000000ULL */
        vars[idx].u.u64 = 0x41e0000000000000ULL;
        vars[idx].tag = QJS_TAG_FLOAT64;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_1() + 1;
}

int64_t STENCIL_CC stencil_dec_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    if (LIKELY(vars[idx].tag == QJS_TAG_INT)) {
        int32_t res;
        if (LIKELY(!__builtin_sub_overflow(vars[idx].u.int32, 1, &res))) {
            vars[idx].u.int32 = res;
            NEXT();
        }
        /* INT32_MIN - 1 = -2147483649.0 = 0xc1e0000000200000ULL */
        vars[idx].u.u64 = 0xc1e0000000200000ULL;
        vars[idx].tag = QJS_TAG_FLOAT64;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_1() + 1;
}

int64_t STENCIL_CC stencil_add_loc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t idx = (uint32_t)imm32_0();
    int64_t t1 = vars[idx].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        int32_t res;
        if (LIKELY(!__builtin_add_overflow(vars[idx].u.int32, sp[-1].u.int32, &res))) {
            vars[idx].u.int32 = res;
            sp--;
            NEXT();
        }
        vars[idx].u.float64 = (double)vars[idx].u.int32 + (double)sp[-1].u.int32;
        vars[idx].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) &&
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) {
        double a = (t1 == QJS_TAG_INT) ? (double)vars[idx].u.int32 : vars[idx].u.float64;
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64;
        vars[idx].u.float64 = a + b;
        vars[idx].tag = QJS_TAG_FLOAT64;
        sp--;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_1() + 1;
}

/* ==================== Comparisons & Branches ==================== */

#define DEF_CMP_OP(name, op) \
int64_t STENCIL_CC stencil_##name(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) { \
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag; \
    if (LIKELY((t1 | t2) == 0)) { \
        sp[-2].u.int32 = (sp[-2].u.int32 op sp[-1].u.int32); \
        sp[-2].tag = QJS_TAG_BOOL; \
        sp--; \
        NEXT(); \
    } \
    if (LIKELY((t1 == QJS_TAG_FLOAT64 || t1 == QJS_TAG_INT) && \
               (t2 == QJS_TAG_FLOAT64 || t2 == QJS_TAG_INT))) { \
        double a = (t1 == QJS_TAG_INT) ? (double)sp[-2].u.int32 : sp[-2].u.float64; \
        double b = (t2 == QJS_TAG_INT) ? (double)sp[-1].u.int32 : sp[-1].u.float64; \
        sp[-2].u.int32 = (a op b); \
        sp[-2].tag = QJS_TAG_BOOL; \
        sp--; \
        NEXT(); \
    } \
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) { \
        SF_CUR_SP(sf) = sp - 2; \
        return -1; \
    } \
    sp--; \
    NEXT(); \
}

DEF_CMP_OP(lt,  <)
DEF_CMP_OP(lte, <=)
DEF_CMP_OP(gt,  >)
DEF_CMP_OP(gte, >=)

int64_t STENCIL_CC stencil_push_this(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = SF_JIT_THIS(sf);
    if (LIKELY(v.tag == QJS_TAG_OBJECT)) {
        dup_val_inline(v);
        sp[0] = v;
        sp++;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_get_var_ref(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    void *vr = SF_JIT_VREFS(sf)[(uint32_t)imm32_0()];
    QjsJitVal v = *VR_PVALUE(vr);
    dup_val_inline(v);
    sp[0] = v;
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_put_var_ref(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    void *vr = SF_JIT_VREFS(sf)[(uint32_t)imm32_0()];
    QjsJitVal *slot = VR_PVALUE(vr);
    QjsJitVal old = *slot;
    *slot = sp[-1];
    sp--;
    free_val_inline(ctx, old, HELPER_0(FreeValFn));
    NEXT();
}

int64_t STENCIL_CC stencil_get_var(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (UNLIKELY(HELPER_0(GetVarFn)(ctx, sf, sp, (uint32_t)imm32_0(), (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp;
        return -1;
    }
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_is_undefined_or_null(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    int r = (v.tag == QJS_TAG_UNDEFINED || v.tag == QJS_TAG_NULL);
    free_val_inline(ctx, v, HELPER_0(FreeValFn));
    sp[-1].u.int32 = r;
    sp[-1].tag = QJS_TAG_BOOL;
    NEXT();
}

int64_t STENCIL_CC stencil_is_null(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    int r = (v.tag == QJS_TAG_NULL);
    free_val_inline(ctx, v, HELPER_0(FreeValFn));
    sp[-1].u.int32 = r;
    sp[-1].tag = QJS_TAG_BOOL;
    NEXT();
}

int64_t STENCIL_CC stencil_is_undefined(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    int r = (v.tag == QJS_TAG_UNDEFINED);
    free_val_inline(ctx, v, HELPER_0(FreeValFn));
    sp[-1].u.int32 = r;
    sp[-1].tag = QJS_TAG_BOOL;
    NEXT();
}

int64_t STENCIL_CC stencil_eq(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        sp[-2].u.int32 = (sp[-2].u.int32 == sp[-1].u.int32);
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (LIKELY(t1 == QJS_TAG_OBJECT && t2 == QJS_TAG_OBJECT)) {
        int eq = (sp[-2].u.ptr == sp[-1].u.ptr);
        FreeValFn f = HELPER_1(FreeValFn);
        free_val_inline(ctx, sp[-2], f);
        free_val_inline(ctx, sp[-1], f);
        sp[-2].u.int32 = eq;
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_neq(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        sp[-2].u.int32 = (sp[-2].u.int32 != sp[-1].u.int32);
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (LIKELY(t1 == QJS_TAG_OBJECT && t2 == QJS_TAG_OBJECT)) {
        int neq = (sp[-2].u.ptr != sp[-1].u.ptr);
        FreeValFn f = HELPER_1(FreeValFn);
        free_val_inline(ctx, sp[-2], f);
        free_val_inline(ctx, sp[-1], f);
        sp[-2].u.int32 = neq;
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_strict_eq(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        sp[-2].u.int32 = (sp[-2].u.int32 == sp[-1].u.int32);
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (LIKELY(t1 == QJS_TAG_OBJECT && t2 == QJS_TAG_OBJECT)) {
        int eq = (sp[-2].u.ptr == sp[-1].u.ptr);
        FreeValFn f = HELPER_1(FreeValFn);
        free_val_inline(ctx, sp[-2], f);
        free_val_inline(ctx, sp[-1], f);
        sp[-2].u.int32 = eq;
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_if_false(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    sp--;
    int b;
    if (LIKELY(v.tag == QJS_TAG_BOOL || v.tag == QJS_TAG_INT)) {
        b = (v.u.int32 != 0);
    } else if (v.tag == QJS_TAG_UNDEFINED || v.tag == QJS_TAG_NULL) {
        b = 0;
    } else {
        b = HELPER_0(ToBoolSlowFn)(ctx, v);
    }
    if (!b) {
        TARGET();
    }
    NEXT();
}

int64_t STENCIL_CC stencil_if_true(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    sp--;
    int b;
    if (LIKELY(v.tag == QJS_TAG_BOOL || v.tag == QJS_TAG_INT)) {
        b = (v.u.int32 != 0);
    } else if (v.tag == QJS_TAG_UNDEFINED || v.tag == QJS_TAG_NULL) {
        b = 0;
    } else {
        b = HELPER_0(ToBoolSlowFn)(ctx, v);
    }
    if (b) {
        TARGET();
    }
    NEXT();
}

int64_t STENCIL_CC stencil_goto(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    TARGET();
}

int64_t STENCIL_CC stencil_strict_neq(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t1 = sp[-2].tag, t2 = sp[-1].tag;
    if (LIKELY((t1 | t2) == 0)) {
        sp[-2].u.int32 = (sp[-2].u.int32 != sp[-1].u.int32);
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (LIKELY(t1 == QJS_TAG_OBJECT && t2 == QJS_TAG_OBJECT)) {
        int neq = (sp[-2].u.ptr != sp[-1].u.ptr);
        FreeValFn f = HELPER_1(FreeValFn);
        free_val_inline(ctx, sp[-2], f);
        free_val_inline(ctx, sp[-1], f);
        sp[-2].u.int32 = neq;
        sp[-2].tag = QJS_TAG_BOOL;
        sp--;
        NEXT();
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_lnot(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal v = sp[-1];
    int b;
    if (LIKELY(v.tag == QJS_TAG_BOOL || v.tag == QJS_TAG_INT)) {
        b = (v.u.int32 != 0);
    } else if (v.tag == QJS_TAG_UNDEFINED || v.tag == QJS_TAG_NULL) {
        b = 0;
    } else {
        b = HELPER_0(ToBoolSlowFn)(ctx, v);
    }
    sp[-1].u.int32 = !b;
    sp[-1].tag = QJS_TAG_BOOL;
    NEXT();
}

int64_t STENCIL_CC stencil_neg(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    int64_t t = sp[-1].tag;
    if (LIKELY(t == QJS_TAG_INT)) {
        int32_t v = sp[-1].u.int32;
        if (LIKELY(v != 0 && v != (-2147483647 - 1))) {
            sp[-1].u.int32 = -v;
            NEXT();
        }
    } else if (t == QJS_TAG_FLOAT64) {
        sp[-1].u.float64 = -sp[-1].u.float64;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_not(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY(sp[-1].tag == QJS_TAG_INT)) {
        sp[-1].u.int32 = ~sp[-1].u.int32;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_inc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY(sp[-1].tag == QJS_TAG_INT)) {
        int32_t res;
        if (LIKELY(!__builtin_add_overflow(sp[-1].u.int32, 1, &res))) {
            sp[-1].u.int32 = res;
            NEXT();
        }
        sp[-1].u.u64 = 0x41e0000000000000ULL;
        sp[-1].tag = QJS_TAG_FLOAT64;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_dec(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY(sp[-1].tag == QJS_TAG_INT)) {
        int32_t res;
        if (LIKELY(!__builtin_sub_overflow(sp[-1].u.int32, 1, &res))) {
            sp[-1].u.int32 = res;
            NEXT();
        }
        sp[-1].u.u64 = 0xc1e0000000200000ULL;
        sp[-1].tag = QJS_TAG_FLOAT64;
        NEXT();
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_post_inc(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY(sp[-1].tag == QJS_TAG_INT)) {
        int32_t v = sp[-1].u.int32, res;
        if (LIKELY(!__builtin_add_overflow(v, 1, &res))) {
            sp[0].u.int32 = res;
            sp[0].tag = QJS_TAG_INT;
            sp++;
            NEXT();
        }
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_post_dec(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    if (LIKELY(sp[-1].tag == QJS_TAG_INT)) {
        int32_t v = sp[-1].u.int32, res;
        if (LIKELY(!__builtin_sub_overflow(v, 1, &res))) {
            sp[0].u.int32 = res;
            sp[0].tag = QJS_TAG_INT;
            sp++;
            NEXT();
        }
    }
    SF_CUR_SP(sf) = sp;
    return (int64_t)(uint32_t)imm32_0() + 1;
}

int64_t STENCIL_CC stencil_goto_back(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    void **int_handler_ptr = (void **)IMM64_0();
    if (UNLIKELY(*int_handler_ptr != NULL)) {
        if (UNLIKELY(HELPER_0(PollIntFn)(ctx) != 0)) {
            SF_CUR_SP(sf) = sp;
            return -1;
        }
    }
    TARGET();
}

/* ==================== JSShape IC Property Access ==================== */

int64_t STENCIL_CC stencil_get_field(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-1];
    QjsJitIc *ic = (QjsJitIc *)IMM64_0();
    uint64_t *proto_epoch_ptr = (uint64_t *)IMM64_1();
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        uint64_t sid = SHAPE_ID(OBJ_SHAPE(p));
        QjsJitIcEntry *e = &ic->entries[0];
        if (LIKELY(e->shape_id == sid)) {
            QjsJitVal val;
            if (LIKELY(e->proto_epoch == 0)) {
                val = OBJ_PROP(p)[e->prop_idx];
                dup_val_inline(val);
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-1] = val;
                NEXT();
            } else if (LIKELY(e->proto_epoch == *proto_epoch_ptr)) {
                val = OBJ_PROP(e->holder)[e->prop_idx];
                dup_val_inline(val);
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-1] = val;
                NEXT();
            }
        }
        for (int k = 1; k < QJS_IC_SLOTS_JIT; k++) {
            e = &ic->entries[k];
            if (e->shape_id == sid) {
                QjsJitVal val;
                if (LIKELY(e->proto_epoch == 0)) {
                    val = OBJ_PROP(p)[e->prop_idx];
                    dup_val_inline(val);
                    free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                    sp[-1] = val;
                    NEXT();
                } else if (LIKELY(e->proto_epoch == *proto_epoch_ptr)) {
                    val = OBJ_PROP(e->holder)[e->prop_idx];
                    dup_val_inline(val);
                    free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                    sp[-1] = val;
                    NEXT();
                }
            }
        }
    }
    if (UNLIKELY(HELPER_0(FieldSlowFn)(ctx, sf, sp, ic) < 0)) {
        SF_CUR_SP(sf) = sp - 1;
        return -1;
    }
    NEXT();
}

int64_t STENCIL_CC stencil_get_field_mono(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-1];
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        if (LIKELY(SHAPE_ID(OBJ_SHAPE(p)) == IMM64_0())) {
            QjsJitVal val = OBJ_PROP(p)[(uint32_t)imm32_0()];
            dup_val_inline(val);
            free_val_inline(ctx, obj, HELPER_1(FreeValFn));
            sp[-1] = val;
            NEXT();
        }
    }
    if (UNLIKELY(HELPER_0(FieldSlowFn)(ctx, sf, sp, (QjsJitIc *)IMM64_1()) < 0)) {
        SF_CUR_SP(sf) = sp - 1;
        return -1;
    }
    NEXT();
}

int64_t STENCIL_CC stencil_get_field2(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-1];
    QjsJitIc *ic = (QjsJitIc *)IMM64_0();
    uint64_t *proto_epoch_ptr = (uint64_t *)IMM64_1();
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        uint64_t sid = SHAPE_ID(OBJ_SHAPE(p));
        QjsJitIcEntry *e = &ic->entries[0];
        if (LIKELY(e->shape_id == sid)) {
            QjsJitVal val;
            if (LIKELY(e->proto_epoch == 0)) {
                val = OBJ_PROP(p)[e->prop_idx];
                dup_val_inline(val);
                sp[0] = val;
                sp++;
                NEXT();
            } else if (LIKELY(e->proto_epoch == *proto_epoch_ptr)) {
                val = OBJ_PROP(e->holder)[e->prop_idx];
                dup_val_inline(val);
                sp[0] = val;
                sp++;
                NEXT();
            }
        }
        for (int k = 1; k < QJS_IC_SLOTS_JIT; k++) {
            e = &ic->entries[k];
            if (e->shape_id == sid) {
                QjsJitVal val;
                if (LIKELY(e->proto_epoch == 0)) {
                    val = OBJ_PROP(p)[e->prop_idx];
                    dup_val_inline(val);
                    sp[0] = val;
                    sp++;
                    NEXT();
                } else if (LIKELY(e->proto_epoch == *proto_epoch_ptr)) {
                    val = OBJ_PROP(e->holder)[e->prop_idx];
                    dup_val_inline(val);
                    sp[0] = val;
                    sp++;
                    NEXT();
                }
            }
        }
    }
    if (UNLIKELY(HELPER_0(FieldSlowFn)(ctx, sf, sp, ic) < 0)) {
        SF_CUR_SP(sf) = sp;
        return -1;
    }
    sp++;
    NEXT();
}

int64_t STENCIL_CC stencil_put_field(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-2];
    QjsJitIc *ic = (QjsJitIc *)IMM64_0();
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        uint64_t sid = SHAPE_ID(OBJ_SHAPE(p));
        QjsJitIcEntry *e = &ic->entries[0];
        if (LIKELY(e->shape_id == sid)) {
            QjsJitVal *slot = &OBJ_PROP(p)[e->prop_idx];
            QjsJitVal old = *slot;
            *slot = sp[-1];
            FreeValFn f = HELPER_1(FreeValFn);
            free_val_inline(ctx, old, f);
            free_val_inline(ctx, obj, f);
            sp -= 2;
            NEXT();
        }
        for (int k = 1; k < QJS_IC_SLOTS_JIT; k++) {
            e = &ic->entries[k];
            if (e->shape_id == sid) {
                QjsJitVal *slot = &OBJ_PROP(p)[e->prop_idx];
                QjsJitVal old = *slot;
                *slot = sp[-1];
                FreeValFn f = HELPER_1(FreeValFn);
                free_val_inline(ctx, old, f);
                free_val_inline(ctx, obj, f);
                sp -= 2;
                NEXT();
            }
        }
    }
    if (UNLIKELY(HELPER_0(FieldSlowFn)(ctx, sf, sp, ic) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp -= 2;
    NEXT();
}

int64_t STENCIL_CC stencil_put_field_mono(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-2];
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        if (LIKELY(SHAPE_ID(OBJ_SHAPE(p)) == IMM64_0())) {
            QjsJitVal *slot = &OBJ_PROP(p)[(uint32_t)imm32_0()];
            QjsJitVal old = *slot;
            *slot = sp[-1];
            FreeValFn f = HELPER_1(FreeValFn);
            free_val_inline(ctx, old, f);
            free_val_inline(ctx, obj, f);
            sp -= 2;
            NEXT();
        }
    }
    if (UNLIKELY(HELPER_0(FieldSlowFn)(ctx, sf, sp, (QjsJitIc *)IMM64_1()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp -= 2;
    NEXT();
}

/* ==================== Array / TypedArray Fast Paths ==================== */

int64_t STENCIL_CC stencil_get_array_el(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-2];
    QjsJitVal idx = sp[-1];
    if (LIKELY(obj.tag == QJS_TAG_OBJECT && idx.tag == QJS_TAG_INT)) {
        void *p = obj.u.ptr;
        uint32_t i = (uint32_t)idx.u.int32;
        if (LIKELY((OBJ_FLAGS2(p) & QJS_OBJ_FAST_ARRAY_MASK) && i < OBJ_ARRAY_COUNT(p))) {
            uint16_t cid = OBJ_CLASS_ID(p);
            if (cid == QJS_CLASS_ARRAY) {
                QjsJitVal v = ((QjsJitVal *)OBJ_ARRAY_PTR(p))[i];
                dup_val_inline(v);
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-2] = v;
                sp--;
                NEXT();
            } else if (cid == QJS_CLASS_INT32_ARRAY) {
                int32_t iv = ((int32_t *)OBJ_ARRAY_PTR(p))[i];
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-2].u.int32 = iv;
                sp[-2].tag = QJS_TAG_INT;
                sp--;
                NEXT();
            } else if (cid == QJS_CLASS_FLOAT64_ARRAY) {
                double dv = ((double *)OBJ_ARRAY_PTR(p))[i];
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-2].u.float64 = dv;
                sp[-2].tag = QJS_TAG_FLOAT64;
                sp--;
                NEXT();
            }
        }
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 2;
        return -1;
    }
    sp--;
    NEXT();
}

int64_t STENCIL_CC stencil_put_array_el(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-3];
    QjsJitVal idx = sp[-2];
    QjsJitVal val = sp[-1];
    if (LIKELY(obj.tag == QJS_TAG_OBJECT && idx.tag == QJS_TAG_INT)) {
        void *p = obj.u.ptr;
        uint32_t i = (uint32_t)idx.u.int32;
        if (LIKELY((OBJ_FLAGS2(p) & QJS_OBJ_FAST_ARRAY_MASK) && i < OBJ_ARRAY_COUNT(p))) {
            uint16_t cid = OBJ_CLASS_ID(p);
            if (cid == QJS_CLASS_ARRAY) {
                QjsJitVal *slot = &((QjsJitVal *)OBJ_ARRAY_PTR(p))[i];
                QjsJitVal old = *slot;
                *slot = val;
                FreeValFn f = HELPER_1(FreeValFn);
                free_val_inline(ctx, old, f);
                free_val_inline(ctx, obj, f);
                sp -= 3;
                NEXT();
            } else if (cid == QJS_CLASS_INT32_ARRAY && val.tag == QJS_TAG_INT) {
                ((int32_t *)OBJ_ARRAY_PTR(p))[i] = val.u.int32;
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp -= 3;
                NEXT();
            } else if (cid == QJS_CLASS_FLOAT64_ARRAY && (val.tag == QJS_TAG_FLOAT64 || val.tag == QJS_TAG_INT)) {
                ((double *)OBJ_ARRAY_PTR(p))[i] = (val.tag == QJS_TAG_INT) ? (double)val.u.int32 : val.u.float64;
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp -= 3;
                NEXT();
            }
        }
    }
    if (UNLIKELY(HELPER_0(BinarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 3;
        return -1;
    }
    sp -= 3;
    NEXT();
}

int64_t STENCIL_CC stencil_get_length(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    QjsJitVal obj = sp[-1];
    if (LIKELY(obj.tag == QJS_TAG_OBJECT)) {
        void *p = obj.u.ptr;
        uint16_t cid = OBJ_CLASS_ID(p);
        if (cid == QJS_CLASS_ARRAY) {
            /* JS_CLASS_ARRAY always stores its length property at prop[0] */
            QjsJitVal len_val = OBJ_PROP(p)[0];
            if (LIKELY(len_val.tag == QJS_TAG_INT)) {
                free_val_inline(ctx, obj, HELPER_1(FreeValFn));
                sp[-1] = len_val;
                NEXT();
            }
        } else if (cid >= 22 && cid <= 33 && (OBJ_FLAGS2(p) & QJS_OBJ_FAST_ARRAY_MASK)) {
            /* TypedArrays store element count directly in u.array.count */
            uint32_t cnt = OBJ_ARRAY_COUNT(p);
            free_val_inline(ctx, obj, HELPER_1(FreeValFn));
            sp[-1].u.int32 = (int32_t)cnt;
            sp[-1].tag = QJS_TAG_INT;
            NEXT();
        }
    }
    if (UNLIKELY(HELPER_0(UnarySlowFn)(ctx, sf, sp, (uint32_t)imm32_0()) < 0)) {
        SF_CUR_SP(sf) = sp - 1;
        return -1;
    }
    NEXT();
}

/* ==================== Calls ==================== */

int64_t STENCIL_CC stencil_call(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t argc = (uint32_t)imm32_0();
    if (UNLIKELY(HELPER_0(CallHelperFn)(ctx, sf, sp, argc, (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - argc - 1;
        return -1;
    }
    sp -= argc;
    NEXT();
}

int64_t STENCIL_CC stencil_call_method(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t argc = (uint32_t)imm32_0();
    if (UNLIKELY(HELPER_0(CallHelperFn)(ctx, sf, sp, argc, (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - argc - 2;
        return -1;
    }
    sp -= (argc + 1);
    NEXT();
}

int64_t STENCIL_CC stencil_tail_call(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t argc = (uint32_t)imm32_0();
    if (UNLIKELY(HELPER_0(CallHelperFn)(ctx, sf, sp, argc, (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - argc - 1;
        return -1;
    }
    sp -= argc;
    SF_JIT_RET(sf) = sp[-1];
    SF_CUR_SP(sf) = sp - 1;
    return 0;
}

int64_t STENCIL_CC stencil_tail_call_method(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t argc = (uint32_t)imm32_0();
    if (UNLIKELY(HELPER_0(CallHelperFn)(ctx, sf, sp, argc, (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - argc - 2;
        return -1;
    }
    sp -= (argc + 1);
    SF_JIT_RET(sf) = sp[-1];
    SF_CUR_SP(sf) = sp - 1;
    return 0;
}

int64_t STENCIL_CC stencil_call_constructor(void *ctx, void *sf, QjsJitVal *sp, QjsJitVal *vars, QjsJitVal *args, QjsJitVal *cpool) {
    uint32_t argc = (uint32_t)imm32_0();
    if (UNLIKELY(HELPER_0(CallHelperFn)(ctx, sf, sp, argc, (uint32_t)imm32_1()) < 0)) {
        SF_CUR_SP(sf) = sp - argc - 2;
        return -1;
    }
    sp -= (argc + 1);
    NEXT();
}
