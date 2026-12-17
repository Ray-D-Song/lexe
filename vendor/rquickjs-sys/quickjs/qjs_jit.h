/*
 * Copy-and-Patch JIT Runtime for QuickJS-NG (x86_64 Linux).
 * Included directly inside quickjs.c so it shares internal types & slow helpers
 * with zero symbol-export overhead and compile-time _Static_assert ABI checks.
 */
#ifndef QJS_JIT_H
#define QJS_JIT_H

#if defined(__linux__) && defined(__x86_64__)

#include <sys/mman.h>
#include <time.h>
#include "qjs_jit_abi.h"
#include "qjs_stencils_x86_64.h"

/* Compile-time ABI layout verification against quickjs.c structs */
_Static_assert(sizeof(JSValue) == sizeof(QjsJitVal), "JSValue size mismatch");
_Static_assert(sizeof(QjsInlineCache) == sizeof(QjsJitIc), "QjsInlineCache size mismatch");
_Static_assert(offsetof(JSStackFrame, cur_pc) == QJS_OFF_SF_CUR_PC, "JSStackFrame.cur_pc offset mismatch");
_Static_assert(offsetof(JSStackFrame, cur_sp) == QJS_OFF_SF_CUR_SP, "JSStackFrame.cur_sp offset mismatch");
_Static_assert(offsetof(JSStackFrame, jit_ret) == QJS_OFF_SF_JIT_RET, "JSStackFrame.jit_ret offset mismatch");
_Static_assert(offsetof(JSStackFrame, jit_this) == QJS_OFF_SF_JIT_THIS, "JSStackFrame.jit_this offset mismatch");
_Static_assert(offsetof(JSStackFrame, jit_var_refs) == QJS_OFF_SF_JIT_VREFS, "JSStackFrame.jit_var_refs offset mismatch");
_Static_assert(offsetof(JSVarRef, pvalue) == QJS_OFF_VR_PVALUE, "JSVarRef.pvalue offset mismatch");
_Static_assert(offsetof(JSObject, class_id) == QJS_OFF_OBJ_CLASS_ID, "JSObject.class_id offset mismatch");
_Static_assert(offsetof(JSObject, shape) == QJS_OFF_OBJ_SHAPE, "JSObject.shape offset mismatch");
_Static_assert(offsetof(JSObject, prop) == QJS_OFF_OBJ_PROP, "JSObject.prop offset mismatch");
_Static_assert(offsetof(JSObject, u.array.u.ptr) == QJS_OFF_OBJ_ARRAY_PTR, "JSObject.u.array.u.ptr offset mismatch");
_Static_assert(offsetof(JSObject, u.array.count) == QJS_OFF_OBJ_ARRAY_COUNT, "JSObject.u.array.count offset mismatch");
_Static_assert(offsetof(JSShape, shape_id) == QJS_OFF_SHAPE_ID, "JSShape.shape_id offset mismatch");
_Static_assert(JS_CLASS_ARRAY == QJS_CLASS_ARRAY, "JS_CLASS_ARRAY mismatch");
_Static_assert(JS_CLASS_INT32_ARRAY == QJS_CLASS_INT32_ARRAY, "JS_CLASS_INT32_ARRAY mismatch");
_Static_assert(JS_CLASS_FLOAT64_ARRAY == QJS_CLASS_FLOAT64_ARRAY, "JS_CLASS_FLOAT64_ARRAY mismatch");

#define QJS_JIT_SLAB_SIZE       (256u * 1024u)
#define QJS_JIT_MAX_CODE_BYTES  (16u * 1024u * 1024u)
#define QJS_JIT_CALL_THRESHOLD  16

typedef struct QjsJitSlab {
    struct QjsJitSlab *next;
    uint8_t *mem;
    size_t size;
    size_t used;
    bool is_exec;
} QjsJitSlab;

typedef int64_t (*QjsJitTrampolineFn)(void *entry, JSContext *ctx, JSStackFrame *sf,
                                      JSValue *sp, JSValue *vars, JSValue *args, JSValue *cpool);

static uint64_t qjs_jit_now_ns(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ULL + (uint64_t)ts.tv_nsec;
}

static QjsJitSlab *qjs_jit_alloc_slab(JSRuntime *rt, size_t min_size)
{
    size_t sz = QJS_JIT_SLAB_SIZE;
    if (min_size > sz)
        sz = (min_size + 4095u) & ~4095u;
    if (rt->jit_code_bytes + sz > QJS_JIT_MAX_CODE_BYTES)
        return NULL;
    void *mem = mmap(NULL, sz, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (mem == MAP_FAILED)
        return NULL;
    QjsJitSlab *slab = js_mallocz_rt(rt, sizeof(*slab));
    if (!slab) {
        munmap(mem, sz);
        return NULL;
    }
    slab->mem = (uint8_t *)mem;
    slab->size = sz;
    slab->used = 0;
    slab->is_exec = false;
    slab->next = rt->jit_slabs;
    rt->jit_slabs = slab;
    return slab;
}

static void qjs_jit_free_slabs(JSRuntime *rt)
{
    QjsJitSlab *s = rt->jit_slabs;
    while (s) {
        QjsJitSlab *next = s->next;
        if (s->mem)
            munmap(s->mem, s->size);
        js_free_rt(rt, s);
        s = next;
    }
    rt->jit_slabs = NULL;
    rt->jit_trampoline = NULL;
}

static bool qjs_jit_ensure_trampoline(JSRuntime *rt)
{
    if (likely(rt->jit_trampoline != NULL))
        return true;
    QjsJitSlab *slab = qjs_jit_alloc_slab(rt, 4096);
    if (!slab)
        return false;
    memcpy(slab->mem, desc_qjs_jit_trampoline.code, desc_qjs_jit_trampoline.size);
    slab->used = (desc_qjs_jit_trampoline.size + 15u) & ~15u;
    if (mprotect(slab->mem, slab->size, PROT_READ | PROT_EXEC) != 0)
        return false;
    slab->is_exec = true;
    rt->jit_trampoline = (void *)slab->mem;
    return true;
}

/* ==================== Runtime C Helpers called by Stencils ==================== */

static void qjs_jit_h_free_value(JSContext *ctx, JSValue v)
{
    js_free_value_rt(ctx->rt, v);
}

static inline JSFunctionBytecode *qjs_jit_sf_b(JSStackFrame *sf)
{
    return JS_VALUE_GET_OBJ(sf->cur_func)->u.func.function_bytecode;
}

static int qjs_jit_h_add_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_add_slow(ctx, sp);
}

static int qjs_jit_h_sub_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_arith_slow(ctx, sp, OP_sub);
}

static int qjs_jit_h_mul_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_arith_slow(ctx, sp, OP_mul);
}

static int qjs_jit_h_div_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_arith_slow(ctx, sp, OP_div);
}

static int qjs_jit_h_mod_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_arith_slow(ctx, sp, OP_mod);
}

static int qjs_jit_h_shl_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_shl);
}

static int qjs_jit_h_sar_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_sar);
}

static int qjs_jit_h_shr_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_shr);
}

static int qjs_jit_h_and_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_and);
}

static int qjs_jit_h_or_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_or);
}

static int qjs_jit_h_xor_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_binary_logic_slow(ctx, sp, OP_xor);
}

static int qjs_jit_h_lt_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_relational_slow(ctx, sp, OP_lt);
}

static int qjs_jit_h_lte_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_relational_slow(ctx, sp, OP_lte);
}

static int qjs_jit_h_gt_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_relational_slow(ctx, sp, OP_gt);
}

static int qjs_jit_h_gte_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_relational_slow(ctx, sp, OP_gte);
}

static int qjs_jit_h_strict_eq_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_strict_eq_slow(ctx, sp, 0);
}

static int qjs_jit_h_strict_neq_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_strict_eq_slow(ctx, sp, 1);
}

static int qjs_jit_h_eq_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_eq_slow(ctx, sp, 0);
}

static int qjs_jit_h_neq_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_eq_slow(ctx, sp, 1);
}

static int qjs_jit_h_get_var(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                             uint32_t atom, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue val = JS_GetGlobalVar(ctx, (JSAtom)atom, false);
    if (unlikely(JS_IsException(val)))
        return -1;
    sp[0] = val;
    return 0;
}

static int qjs_jit_h_put_var(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                             uint32_t atom, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    int ret = JS_SetGlobalVar(ctx, (JSAtom)atom, sp[-1], 0);
    return (ret < 0) ? -1 : 0;
}

static int qjs_jit_h_object(JSContext *ctx, JSValue *sp)
{
    JSValue v = JS_NewObject(ctx);
    if (unlikely(JS_IsException(v)))
        return -1;
    sp[0] = v;
    return 0;
}

static int qjs_jit_h_to_propkey_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue v = JS_ToPropertyKey(ctx, sp[-1]);
    if (unlikely(JS_IsException(v)))
        return -1;
    JS_FreeValue(ctx, sp[-1]);
    sp[-1] = v;
    return 0;
}

static int qjs_jit_h_to_propkey2_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    if (unlikely(JS_IsUndefined(sp[-2]) || JS_IsNull(sp[-2]))) {
        JS_ThrowTypeError(ctx, "value has no property");
        return -1;
    }
    JSValue v = JS_ToPropertyKey(ctx, sp[-1]);
    if (unlikely(JS_IsException(v)))
        return -1;
    JS_FreeValue(ctx, sp[-1]);
    sp[-1] = v;
    return 0;
}

static int qjs_jit_h_instanceof(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    return js_operator_instanceof(ctx, sp);
}

static int qjs_jit_h_typeof(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    (void)sf; (void)pc_off;
    JSValue op1 = sp[-1];
    JSAtom atom = js_operator_typeof(ctx, op1);
    JS_FreeValue(ctx, op1);
    sp[-1] = JS_AtomToString(ctx, atom);
    return 0;
}

static int qjs_jit_h_call_constructor(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                                      uint32_t argc, uint32_t pc_off)
{
    JSValue *call_argv = sp - argc;
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue ret_val = JS_CallConstructorInternal(ctx, call_argv[-2], call_argv[-1],
                                                 (int)argc, vc(call_argv), 0);
    if (unlikely(JS_IsException(ret_val)))
        return -1;
    for (int i = -2; i < (int)argc; i++)
        JS_FreeValue(ctx, call_argv[i]);
    call_argv[-2] = ret_val;
    return 0;
}

static int qjs_jit_h_to_bool_slow(JSContext *ctx, JSValue v)
{
    int b = JS_ToBool(ctx, v);
    JS_FreeValue(ctx, v);
    return b;
}

static int qjs_jit_h_get_field_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                                    QjsInlineCache *ic)
{
    JSRuntime *rt = ctx->rt;
    JSAtom atom = (JSAtom)ic->atom;
    uint32_t pc_off = ic->next_pc_off;
    JSValue obj = sp[-1], val;
    if (unlikely(rt->cpjit_metrics)) rt->ic_misses++;
    if (likely(JS_VALUE_GET_TAG(obj) == JS_TAG_OBJECT)) {
        JSObject *orig_p = JS_VALUE_GET_OBJ(obj);
        JSObject *p = orig_p;
        JSProperty *pr;
        JSShapeProperty *prs;
        for (;;) {
            prs = find_own_property(&pr, p, atom);
            if (prs) {
                if (unlikely(prs->flags & JS_PROP_TMASK))
                    goto slow;
                val = js_dup(pr->u.value);
                if (p == orig_p) {
                    qjs_ic_record(ic, orig_p->shape->shape_id, 0, NULL,
                                  (uint32_t)(pr - p->prop));
                } else {
                    qjs_ic_record(ic, orig_p->shape->shape_id, rt->proto_epoch,
                                  p, (uint32_t)(pr - p->prop));
                }
                JS_FreeValue(ctx, obj);
                sp[-1] = val;
                return 0;
            }
            if (unlikely(p->is_exotic)) {
                obj = JS_MKPTR(JS_TAG_OBJECT, p);
                goto slow;
            }
            p = p->shape->proto;
            if (!p) {
                JS_FreeValue(ctx, sp[-1]);
                sp[-1] = JS_UNDEFINED;
                return 0;
            }
        }
    }
 slow:
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    val = JS_GetPropertyInternal(ctx, obj, atom, sp[-1], false);
    JS_FreeValue(ctx, sp[-1]);
    if (unlikely(JS_IsException(val)))
        return -1;
    sp[-1] = val;
    return 0;
}

static int qjs_jit_h_get_field2_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                                     QjsInlineCache *ic)
{
    JSRuntime *rt = ctx->rt;
    JSAtom atom = (JSAtom)ic->atom;
    uint32_t pc_off = ic->next_pc_off;
    JSValue obj = sp[-1], val;
    if (unlikely(rt->cpjit_metrics)) rt->ic_misses++;
    if (likely(JS_VALUE_GET_TAG(obj) == JS_TAG_OBJECT)) {
        JSObject *orig_p = JS_VALUE_GET_OBJ(obj);
        JSObject *p = orig_p;
        JSProperty *pr;
        JSShapeProperty *prs;
        for (;;) {
            prs = find_own_property(&pr, p, atom);
            if (prs) {
                if (unlikely(prs->flags & JS_PROP_TMASK))
                    goto slow;
                val = js_dup(pr->u.value);
                if (p == orig_p) {
                    qjs_ic_record(ic, orig_p->shape->shape_id, 0, NULL,
                                  (uint32_t)(pr - p->prop));
                } else {
                    qjs_ic_record(ic, orig_p->shape->shape_id, rt->proto_epoch,
                                  p, (uint32_t)(pr - p->prop));
                }
                sp[0] = val;
                return 0;
            }
            if (unlikely(p->is_exotic)) {
                obj = JS_MKPTR(JS_TAG_OBJECT, p);
                goto slow;
            }
            p = p->shape->proto;
            if (!p) {
                sp[0] = JS_UNDEFINED;
                return 0;
            }
        }
    }
 slow:
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    val = JS_GetPropertyInternal(ctx, obj, atom, sp[-1], false);
    if (unlikely(JS_IsException(val)))
        return -1;
    sp[0] = val;
    return 0;
}

static int qjs_jit_h_put_field_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                                    QjsInlineCache *ic)
{
    JSRuntime *rt = ctx->rt;
    JSAtom atom = (JSAtom)ic->atom;
    uint32_t pc_off = ic->next_pc_off;
    JSValue obj = sp[-2];
    if (unlikely(rt->cpjit_metrics)) rt->ic_misses++;
    if (likely(JS_VALUE_GET_TAG(obj) == JS_TAG_OBJECT)) {
        JSObject *p = JS_VALUE_GET_OBJ(obj);
        JSProperty *pr;
        JSShapeProperty *prs = find_own_property(&pr, p, atom);
        if (prs && likely((prs->flags & (JS_PROP_TMASK | JS_PROP_WRITABLE | JS_PROP_LENGTH)) == JS_PROP_WRITABLE)) {
            qjs_ic_record(ic, p->shape->shape_id, 0, NULL, (uint32_t)(pr - p->prop));
            set_value(ctx, &pr->u.value, sp[-1]);
            JS_FreeValue(ctx, obj);
            return 0;
        }
    }
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    int ret = JS_SetPropertyInternal2(ctx, obj, atom, sp[-1], obj, JS_PROP_THROW_STRICT);
    JS_FreeValue(ctx, obj);
    return (ret < 0) ? -1 : 0;
}

static int qjs_jit_h_get_array_el_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue val = JS_GetPropertyValue(ctx, sp[-2], sp[-1]);
    JS_FreeValue(ctx, sp[-2]);
    if (unlikely(JS_IsException(val)))
        return -1;
    sp[-2] = val;
    return 0;
}

static int qjs_jit_h_put_array_el_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    int ret = JS_SetPropertyValue(ctx, sp[-3], sp[-2], sp[-1], JS_PROP_THROW_STRICT);
    JS_FreeValue(ctx, sp[-3]);
    return (ret < 0) ? -1 : 0;
}

static int qjs_jit_h_get_length_slow(JSContext *ctx, JSStackFrame *sf, JSValue *sp, uint32_t pc_off)
{
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue val = JS_GetProperty(ctx, sp[-1], JS_ATOM_length);
    JS_FreeValue(ctx, sp[-1]);
    if (unlikely(JS_IsException(val)))
        return -1;
    sp[-1] = val;
    return 0;
}

static int qjs_jit_h_call(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                          uint32_t argc, uint32_t pc_off)
{
    JSValue *call_argv = sp - argc;
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue ret_val = JS_CallInternal(ctx, call_argv[-1], JS_UNDEFINED,
                                      JS_UNDEFINED, (int)argc, vc(call_argv), 0);
    if (unlikely(JS_IsException(ret_val)))
        return -1;
    for (int i = -1; i < (int)argc; i++)
        JS_FreeValue(ctx, call_argv[i]);
    call_argv[-1] = ret_val;
    return 0;
}

static int qjs_jit_h_call_method(JSContext *ctx, JSStackFrame *sf, JSValue *sp,
                                 uint32_t argc, uint32_t pc_off)
{
    JSValue *call_argv = sp - argc;
    sf->cur_pc = qjs_jit_sf_b(sf)->byte_code_buf + pc_off;
    JSValue ret_val = JS_CallInternal(ctx, call_argv[-1], call_argv[-2],
                                      JS_UNDEFINED, (int)argc, vc(call_argv), 0);
    if (unlikely(JS_IsException(ret_val)))
        return -1;
    for (int i = -2; i < (int)argc; i++)
        JS_FreeValue(ctx, call_argv[i]);
    call_argv[-2] = ret_val;
    return 0;
}

static int qjs_jit_h_poll_interrupt(JSContext *ctx)
{
    return js_poll_interrupts(ctx) ? -1 : 0;
}

/* ==================== Bytecode -> Copy-and-Patch Compiler ==================== */

typedef struct QjsInsnPlan {
    const QjsStencilDesc *desc;
    uint32_t pc_off;
    uint32_t next_pc_off;
    uint32_t native_off;
    uint32_t emit_len;
    int32_t target_pc;   /* -1 if no branch */
    int32_t imm32_0;
    int32_t imm32_1;
    uint64_t imm64_0;
    uint64_t imm64_1;
    void *helper_0;
    void *helper_1;
} QjsInsnPlan;

static void qjs_jit_select_stencil(JSRuntime *rt, JSFunctionBytecode *b,
                                   uint32_t pos, uint32_t sz, QjsInsnPlan *p)
{
    const uint8_t *buf = b->byte_code_buf;
    uint8_t op = buf[pos];
    memset(p, 0, sizeof(*p));
    p->pc_off = pos;
    p->next_pc_off = pos + sz;
    p->target_pc = -1;

    switch (op) {
    case OP_return:
        p->desc = &desc_stencil_return;
        return;
    case OP_return_undef:
        p->desc = &desc_stencil_return_undef;
        return;
    case OP_push_minus1:
        p->desc = &desc_stencil_push_i32; p->imm32_0 = -1; return;
    case OP_push_0: case OP_push_1: case OP_push_2: case OP_push_3:
    case OP_push_4: case OP_push_5: case OP_push_6: case OP_push_7:
        p->desc = &desc_stencil_push_i32; p->imm32_0 = (int32_t)(op - OP_push_0); return;
    case OP_push_i8:
        p->desc = &desc_stencil_push_i32; p->imm32_0 = (int8_t)buf[pos + 1]; return;
    case OP_push_i16:
        p->desc = &desc_stencil_push_i32; p->imm32_0 = (int16_t)get_u16(buf + pos + 1); return;
    case OP_push_i32:
        p->desc = &desc_stencil_push_i32; p->imm32_0 = (int32_t)get_u32(buf + pos + 1); return;
    case OP_undefined:
        p->desc = &desc_stencil_push_special; p->imm32_0 = 0; p->imm32_1 = JS_TAG_UNDEFINED; return;
    case OP_null:
        p->desc = &desc_stencil_push_special; p->imm32_0 = 0; p->imm32_1 = JS_TAG_NULL; return;
    case OP_push_false:
        p->desc = &desc_stencil_push_special; p->imm32_0 = 0; p->imm32_1 = JS_TAG_BOOL; return;
    case OP_push_true:
        p->desc = &desc_stencil_push_special; p->imm32_0 = 1; p->imm32_1 = JS_TAG_BOOL; return;
    case OP_push_const8:
        p->desc = &desc_stencil_push_const; p->imm32_0 = buf[pos + 1]; return;
    case OP_push_const:
        p->desc = &desc_stencil_push_const; p->imm32_0 = (int32_t)get_u32(buf + pos + 1); return;

    case OP_get_loc0_loc1:
        p->desc = &desc_stencil_get_loc0_loc1; return;
    case OP_set_loc_uninitialized:
        p->desc = &desc_stencil_set_loc_uninit; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_get_loc_check:
        p->desc = &desc_stencil_get_loc_check; p->imm32_0 = get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)pos; return;
    case OP_put_loc_check:
        p->desc = &desc_stencil_put_loc_check; p->imm32_0 = get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)pos; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_loc_check_init:
        p->desc = &desc_stencil_put_loc; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;

    case OP_get_loc0: case OP_get_loc1: case OP_get_loc2: case OP_get_loc3:
        p->desc = &desc_stencil_get_loc; p->imm32_0 = (int32_t)(op - OP_get_loc0); return;
    case OP_get_loc8:
        p->desc = &desc_stencil_get_loc; p->imm32_0 = buf[pos + 1]; return;
    case OP_get_loc:
        p->desc = &desc_stencil_get_loc; p->imm32_0 = get_u16(buf + pos + 1); return;

    case OP_put_loc0: case OP_put_loc1: case OP_put_loc2: case OP_put_loc3:
        p->desc = &desc_stencil_put_loc; p->imm32_0 = (int32_t)(op - OP_put_loc0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_loc8:
        p->desc = &desc_stencil_put_loc; p->imm32_0 = buf[pos + 1];
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_loc:
        p->desc = &desc_stencil_put_loc; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;

    case OP_set_loc0: case OP_set_loc1: case OP_set_loc2: case OP_set_loc3:
        p->desc = &desc_stencil_set_loc; p->imm32_0 = (int32_t)(op - OP_set_loc0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_set_loc8:
        p->desc = &desc_stencil_set_loc; p->imm32_0 = buf[pos + 1];
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_set_loc:
        p->desc = &desc_stencil_set_loc; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;

    case OP_get_arg0: case OP_get_arg1: case OP_get_arg2: case OP_get_arg3:
        p->desc = &desc_stencil_get_arg; p->imm32_0 = (int32_t)(op - OP_get_arg0); return;
    case OP_get_arg:
        p->desc = &desc_stencil_get_arg; p->imm32_0 = get_u16(buf + pos + 1); return;
    case OP_put_arg0: case OP_put_arg1: case OP_put_arg2: case OP_put_arg3:
        p->desc = &desc_stencil_put_arg; p->imm32_0 = (int32_t)(op - OP_put_arg0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_arg:
        p->desc = &desc_stencil_put_arg; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_set_arg0: case OP_set_arg1: case OP_set_arg2: case OP_set_arg3:
        p->desc = &desc_stencil_set_arg; p->imm32_0 = (int32_t)(op - OP_set_arg0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_set_arg:
        p->desc = &desc_stencil_set_arg; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;

    case OP_dup:
        p->desc = &desc_stencil_dup; return;
    case OP_drop:
        p->desc = &desc_stencil_drop; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_swap:
        p->desc = &desc_stencil_swap; return;
    case OP_nip:
        p->desc = &desc_stencil_nip; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_insert2:
        p->desc = &desc_stencil_insert2; return;
    case OP_insert3:
        p->desc = &desc_stencil_insert3; return;
    case OP_perm3:
        p->desc = &desc_stencil_perm3; return;
    case OP_rot3l:
        p->desc = &desc_stencil_rot3l; return;
    case OP_dup1:
        p->desc = &desc_stencil_dup1; return;
    case OP_dup2:
        p->desc = &desc_stencil_dup2; return;
    case OP_set_var_ref0: case OP_set_var_ref1: case OP_set_var_ref2: case OP_set_var_ref3:
        p->desc = &desc_stencil_set_var_ref; p->imm32_0 = (int32_t)(op - OP_set_var_ref0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_set_var_ref:
        p->desc = &desc_stencil_set_var_ref; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_var:
        p->desc = &desc_stencil_put_var; p->imm32_0 = (int32_t)get_u32(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off; p->helper_0 = (void *)qjs_jit_h_put_var; return;
    case OP_object:
        p->desc = &desc_stencil_object; p->helper_0 = (void *)qjs_jit_h_object; return;
    case OP_to_propkey:
        p->desc = &desc_stencil_to_propkey; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_to_propkey_slow; return;
    case OP_to_propkey2:
        p->desc = &desc_stencil_to_propkey2; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_to_propkey2_slow; return;
    case OP_instanceof:
        p->desc = &desc_stencil_instanceof; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_instanceof; return;
    case OP_typeof:
        p->desc = &desc_stencil_typeof; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_typeof; return;

    case OP_add:
        p->desc = &desc_stencil_add; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_add_slow; return;
    case OP_sub:
        p->desc = &desc_stencil_sub; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_sub_slow; return;
    case OP_mul:
        p->desc = &desc_stencil_mul; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_mul_slow; return;
    case OP_div:
        p->desc = &desc_stencil_div; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_div_slow; return;
    case OP_mod:
        p->desc = &desc_stencil_mod; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_mod_slow; return;
    case OP_shl:
        p->desc = &desc_stencil_shl; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_shl_slow; return;
    case OP_sar:
        p->desc = &desc_stencil_sar; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_sar_slow; return;
    case OP_shr:
        p->desc = &desc_stencil_shr; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_shr_slow; return;
    case OP_and:
        p->desc = &desc_stencil_and; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_and_slow; return;
    case OP_or:
        p->desc = &desc_stencil_or; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_or_slow; return;
    case OP_xor:
        p->desc = &desc_stencil_xor; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_xor_slow; return;
    case OP_inc_loc:
        p->desc = &desc_stencil_inc_loc; p->imm32_0 = buf[pos + 1]; p->imm32_1 = (int32_t)pos; return;
    case OP_dec_loc:
        p->desc = &desc_stencil_dec_loc; p->imm32_0 = buf[pos + 1]; p->imm32_1 = (int32_t)pos; return;
    case OP_add_loc:
        p->desc = &desc_stencil_add_loc; p->imm32_0 = buf[pos + 1]; p->imm32_1 = (int32_t)pos; return;

    case OP_lt:
        p->desc = &desc_stencil_lt; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_lt_slow; return;
    case OP_lte:
        p->desc = &desc_stencil_lte; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_lte_slow; return;
    case OP_gt:
        p->desc = &desc_stencil_gt; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_gt_slow; return;
    case OP_gte:
        p->desc = &desc_stencil_gte; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_gte_slow; return;
    case OP_push_this:
        p->desc = &desc_stencil_push_this; p->imm32_0 = (int32_t)pos; return;
    case OP_get_var_ref0: case OP_get_var_ref1: case OP_get_var_ref2: case OP_get_var_ref3:
        p->desc = &desc_stencil_get_var_ref; p->imm32_0 = (int32_t)(op - OP_get_var_ref0); return;
    case OP_get_var_ref:
        p->desc = &desc_stencil_get_var_ref; p->imm32_0 = get_u16(buf + pos + 1); return;
    case OP_put_var_ref0: case OP_put_var_ref1: case OP_put_var_ref2: case OP_put_var_ref3:
        p->desc = &desc_stencil_put_var_ref; p->imm32_0 = (int32_t)(op - OP_put_var_ref0);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_put_var_ref:
        p->desc = &desc_stencil_put_var_ref; p->imm32_0 = get_u16(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_get_var:
        p->desc = &desc_stencil_get_var; p->imm32_0 = (int32_t)get_u32(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off; p->helper_0 = (void *)qjs_jit_h_get_var; return;
    case OP_is_undefined_or_null:
        p->desc = &desc_stencil_is_undefined_or_null; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_is_null:
        p->desc = &desc_stencil_is_null; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_is_undefined:
        p->desc = &desc_stencil_is_undefined; p->helper_0 = (void *)qjs_jit_h_free_value; return;
    case OP_eq:
        p->desc = &desc_stencil_eq; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_eq_slow; p->helper_1 = (void *)qjs_jit_h_free_value; return;
    case OP_neq:
        p->desc = &desc_stencil_neq; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_neq_slow; p->helper_1 = (void *)qjs_jit_h_free_value; return;

    case OP_strict_eq:
        p->desc = &desc_stencil_strict_eq; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_strict_eq_slow;
        p->helper_1 = (void *)qjs_jit_h_free_value; return;
    case OP_strict_neq:
        p->desc = &desc_stencil_strict_neq; p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_strict_neq_slow;
        p->helper_1 = (void *)qjs_jit_h_free_value; return;
    case OP_lnot:
        p->desc = &desc_stencil_lnot; p->helper_0 = (void *)qjs_jit_h_to_bool_slow; return;
    case OP_neg:
        p->desc = &desc_stencil_neg; p->imm32_0 = (int32_t)pos; return;
    case OP_not:
        p->desc = &desc_stencil_not; p->imm32_0 = (int32_t)pos; return;
    case OP_inc:
        p->desc = &desc_stencil_inc; p->imm32_0 = (int32_t)pos; return;
    case OP_dec:
        p->desc = &desc_stencil_dec; p->imm32_0 = (int32_t)pos; return;
    case OP_post_inc:
        p->desc = &desc_stencil_post_inc; p->imm32_0 = (int32_t)pos; return;
    case OP_post_dec:
        p->desc = &desc_stencil_post_dec; p->imm32_0 = (int32_t)pos; return;

    case OP_if_false8:
        p->desc = &desc_stencil_if_false;
        p->target_pc = (int32_t)(pos + 1) + (int8_t)buf[pos + 1];
        p->helper_0 = (void *)qjs_jit_h_to_bool_slow; return;
    case OP_if_false:
        p->desc = &desc_stencil_if_false;
        p->target_pc = (int32_t)(pos + 1) + (int32_t)get_u32(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_to_bool_slow; return;
    case OP_if_true8:
        p->desc = &desc_stencil_if_true;
        p->target_pc = (int32_t)(pos + 1) + (int8_t)buf[pos + 1];
        p->helper_0 = (void *)qjs_jit_h_to_bool_slow; return;
    case OP_if_true:
        p->desc = &desc_stencil_if_true;
        p->target_pc = (int32_t)(pos + 1) + (int32_t)get_u32(buf + pos + 1);
        p->helper_0 = (void *)qjs_jit_h_to_bool_slow; return;
    case OP_goto8: {
        int32_t diff = (int8_t)buf[pos + 1];
        p->target_pc = (int32_t)(pos + 1) + diff;
        if (diff < 0) {
            p->desc = &desc_stencil_goto_back;
            p->imm64_0 = (uint64_t)(uintptr_t)&rt->interrupt_handler;
            p->helper_0 = (void *)qjs_jit_h_poll_interrupt;
        } else {
            p->desc = &desc_stencil_goto;
        }
        return;
    }
    case OP_goto16: {
        int32_t diff = (int16_t)get_u16(buf + pos + 1);
        p->target_pc = (int32_t)(pos + 1) + diff;
        if (diff < 0) {
            p->desc = &desc_stencil_goto_back;
            p->imm64_0 = (uint64_t)(uintptr_t)&rt->interrupt_handler;
            p->helper_0 = (void *)qjs_jit_h_poll_interrupt;
        } else {
            p->desc = &desc_stencil_goto;
        }
        return;
    }
    case OP_goto: {
        int32_t diff = (int32_t)get_u32(buf + pos + 1);
        p->target_pc = (int32_t)(pos + 1) + diff;
        if (diff < 0) {
            p->desc = &desc_stencil_goto_back;
            p->imm64_0 = (uint64_t)(uintptr_t)&rt->interrupt_handler;
            p->helper_0 = (void *)qjs_jit_h_poll_interrupt;
        } else {
            p->desc = &desc_stencil_goto;
        }
        return;
    }

    case OP_get_field:
    case OP_get_field2:
    case OP_put_field: {
        if (b->ic_table && b->ic_pc_map && b->ic_pc_map[pos] != 0) {
            QjsInlineCache *ic = &b->ic_table[b->ic_pc_map[pos] - 1];
            p->helper_1 = (void *)qjs_jit_h_free_value;
            p->imm64_0 = (uint64_t)(uintptr_t)ic;
            p->imm64_1 = (uint64_t)(uintptr_t)&rt->proto_epoch;
            if (op == OP_get_field) {
                p->desc = &desc_stencil_get_field;
                p->helper_0 = (void *)qjs_jit_h_get_field_slow;
            } else if (op == OP_get_field2) {
                p->desc = &desc_stencil_get_field2;
                p->helper_0 = (void *)qjs_jit_h_get_field2_slow;
            } else {
                p->desc = &desc_stencil_put_field;
                p->helper_0 = (void *)qjs_jit_h_put_field_slow;
            }
            return;
        }
        break;
    }

    case OP_get_array_el:
        p->desc = &desc_stencil_get_array_el;
        p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_get_array_el_slow;
        p->helper_1 = (void *)qjs_jit_h_free_value;
        return;
    case OP_put_array_el:
        p->desc = &desc_stencil_put_array_el;
        p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_put_array_el_slow;
        p->helper_1 = (void *)qjs_jit_h_free_value;
        return;
    case OP_get_length:
        p->desc = &desc_stencil_get_length;
        p->imm32_0 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_get_length_slow;
        p->helper_1 = (void *)qjs_jit_h_free_value;
        return;

    case OP_call0: case OP_call1: case OP_call2: case OP_call3:
        p->desc = &desc_stencil_call;
        p->imm32_0 = (int32_t)(op - OP_call0);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call;
        return;
    case OP_call:
        p->desc = &desc_stencil_call;
        p->imm32_0 = (int32_t)get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call;
        return;
    case OP_call_method:
        p->desc = &desc_stencil_call_method;
        p->imm32_0 = (int32_t)get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call_method;
        return;
    case OP_tail_call:
        p->desc = &desc_stencil_tail_call;
        p->imm32_0 = (int32_t)get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call;
        return;
    case OP_tail_call_method:
        p->desc = &desc_stencil_tail_call_method;
        p->imm32_0 = (int32_t)get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call_method;
        return;
    case OP_call_constructor:
        p->desc = &desc_stencil_call_constructor;
        p->imm32_0 = (int32_t)get_u16(buf + pos + 1);
        p->imm32_1 = (int32_t)p->next_pc_off;
        p->helper_0 = (void *)qjs_jit_h_call_constructor;
        return;

    default:
        break;
    }

    /* Fallback: clean bailout to interpreter at exact (pos, sp) */
    p->desc = &desc_stencil_bailout;
    p->imm32_0 = (int32_t)pos;
}

static void qjs_jit_compile_func(JSRuntime *rt, JSFunctionBytecode *b)
{
    if (!rt->jit_enabled || b->jit_entry || b->jit_failed)
        return;
    if (b->func_kind != JS_FUNC_NORMAL || !b->byte_code_buf ||
        b->byte_code_len <= 0 || b->byte_code_len > 16384) {
        b->jit_failed = 1;
        return;
    }
    if (!qjs_jit_ensure_trampoline(rt)) {
        b->jit_failed = 1;
        return;
    }
    if (!b->ic_init_done && rt->ic_enabled)
        qjs_init_ic_table(rt, b);

    uint64_t t0 = qjs_jit_now_ns();
    int len = b->byte_code_len;
    const uint8_t *buf = b->byte_code_buf;

    /* Count instructions */
    int n_insns = 0, pos = 0;
    while (pos < len) {
        int sz = short_opcode_info(buf[pos]).size;
        if (sz <= 0 || pos + sz > len) {
            b->jit_failed = 1;
            return;
        }
        n_insns++;
        pos += sz;
    }
    if (n_insns == 0) {
        b->jit_failed = 1;
        return;
    }

    QjsInsnPlan *plans = js_malloc_rt(rt, sizeof(QjsInsnPlan) * (size_t)n_insns);
    uint32_t *pc_to_off = js_malloc_rt(rt, sizeof(uint32_t) * (size_t)len);
    if (!plans || !pc_to_off) {
        js_free_rt(rt, plans);
        js_free_rt(rt, pc_to_off);
        b->jit_failed = 1;
        return;
    }
    memset(pc_to_off, 0xff, sizeof(uint32_t) * (size_t)len);

    /* Pass 1: select stencils and compute native offsets */
    uint32_t cur_off = 0;
    int idx = 0;
    pos = 0;
    while (pos < len) {
        int sz = short_opcode_info(buf[pos]).size;
        QjsInsnPlan *pl = &plans[idx];
        qjs_jit_select_stencil(rt, b, (uint32_t)pos, (uint32_t)sz, pl);
        pl->native_off = cur_off;
        pc_to_off[pos] = cur_off;
        /* Use fallthrough_size when there is a following instruction right after */
        if (idx + 1 < n_insns && pl->desc->fallthrough_size < pl->desc->size) {
            pl->emit_len = pl->desc->fallthrough_size;
        } else {
            pl->emit_len = pl->desc->size;
        }
        cur_off += pl->emit_len;
        pos += sz;
        idx++;
    }

    /* Validate all branch targets */
    for (int i = 0; i < n_insns; i++) {
        if (plans[i].target_pc >= 0) {
            if (plans[i].target_pc >= len || pc_to_off[plans[i].target_pc] == 0xffffffffu) {
                js_free_rt(rt, plans);
                js_free_rt(rt, pc_to_off);
                b->jit_failed = 1;
                return;
            }
        }
    }

    /* Allocate from W^X slab */
    size_t alloc_len = (cur_off + 15u) & ~15u;
    QjsJitSlab *slab = rt->jit_slabs;
    if (!slab || slab->used + alloc_len > slab->size) {
        slab = qjs_jit_alloc_slab(rt, alloc_len);
        if (!slab) {
            js_free_rt(rt, plans);
            js_free_rt(rt, pc_to_off);
            b->jit_failed = 1;
            return;
        }
    }
    if (slab->is_exec) {
        if (mprotect(slab->mem, slab->size, PROT_READ | PROT_WRITE) != 0) {
            js_free_rt(rt, plans);
            js_free_rt(rt, pc_to_off);
            b->jit_failed = 1;
            return;
        }
        slab->is_exec = false;
    }

    uint8_t *base = slab->mem + slab->used;
    slab->used += alloc_len;

    /* Pass 2: memcpy stencils and patch relocations */
    for (int i = 0; i < n_insns; i++) {
        QjsInsnPlan *pl = &plans[i];
        const QjsStencilDesc *d = pl->desc;
        uint8_t *dst = base + pl->native_off;
        memcpy(dst, d->code, pl->emit_len);

        uint8_t *next_addr = (i + 1 < n_insns) ? (base + plans[i + 1].native_off) : dst;
        uint8_t *target_addr = (pl->target_pc >= 0) ? (base + pc_to_off[pl->target_pc]) : dst;

        for (uint8_t j = 0; j < d->patch_count; j++) {
            const QjsStencilPatch *pt = &d->patches[j];
            if (pt->offset >= pl->emit_len)
                continue; /* stripped trailing jmp _QJS_NEXT */
            uint8_t *patch_loc = dst + pt->offset;
            uint64_t val = 0;
            switch (pt->kind) {
            case QJS_PATCH_NEXT:     val = (uint64_t)(uintptr_t)next_addr; break;
            case QJS_PATCH_TARGET:   val = (uint64_t)(uintptr_t)target_addr; break;
            case QJS_PATCH_IMM32_0:  val = (uint64_t)(uint32_t)pl->imm32_0; break;
            case QJS_PATCH_IMM32_1:  val = (uint64_t)(uint32_t)pl->imm32_1; break;
            case QJS_PATCH_IMM64_0:  val = pl->imm64_0; break;
            case QJS_PATCH_IMM64_1:  val = pl->imm64_1; break;
            case QJS_PATCH_HELPER_0: val = (uint64_t)(uintptr_t)pl->helper_0; break;
            case QJS_PATCH_HELPER_1: val = (uint64_t)(uintptr_t)pl->helper_1; break;
            }
            if (pt->reloc_type == QJS_RELOC_PC32) {
                int64_t rel = (int64_t)val - (int64_t)(uintptr_t)patch_loc + (int64_t)pt->addend;
                int32_t rel32 = (int32_t)rel;
                memcpy(patch_loc, &rel32, 4);
            } else if (pt->reloc_type == QJS_RELOC_ABS32) {
                uint32_t v32 = (uint32_t)(val + (uint64_t)(int64_t)pt->addend);
                memcpy(patch_loc, &v32, 4);
            } else if (pt->reloc_type == QJS_RELOC_ABS64) {
                uint64_t v64 = val + (uint64_t)(int64_t)pt->addend;
                memcpy(patch_loc, &v64, 8);
            }
        }
    }

    if (mprotect(slab->mem, slab->size, PROT_READ | PROT_EXEC) != 0) {
        js_free_rt(rt, plans);
        js_free_rt(rt, pc_to_off);
        b->jit_failed = 1;
        return;
    }
    slab->is_exec = true;

    b->jit_entry = base;
    b->jit_pc_to_off = pc_to_off;
    js_free_rt(rt, plans);

    rt->jit_compiled_funcs++;
    rt->jit_code_bytes += cur_off;
    rt->jit_compile_ns += (qjs_jit_now_ns() - t0);
}

static inline int64_t qjs_jit_enter(JSRuntime *rt, void *entry, JSContext *ctx,
                                    JSStackFrame *sf, JSValue *sp,
                                    JSValue *var_buf, JSValue *arg_buf, JSValue *cpool)
{
    QjsJitTrampolineFn tramp = (QjsJitTrampolineFn)rt->jit_trampoline;
    return tramp(entry, ctx, sf, sp, var_buf, arg_buf, cpool);
}

#endif /* __linux__ && __x86_64__ */
#endif /* QJS_JIT_H */
