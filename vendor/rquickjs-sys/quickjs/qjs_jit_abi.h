#ifndef QJS_JIT_ABI_H
#define QJS_JIT_ABI_H

#include <stdint.h>
#include <stddef.h>

/* 64-bit QuickJS-NG JSValue layout (!JS_NAN_BOXING) */
typedef struct QjsJitVal {
    union {
        int32_t int32;
        double float64;
        void *ptr;
        uint64_t u64;
    } u;
    int64_t tag;
} QjsJitVal;

#define QJS_TAG_SYMBOL      (-8)
#define QJS_TAG_STRING      (-7)
#define QJS_TAG_OBJECT      (-1)
#define QJS_TAG_INT         0
#define QJS_TAG_BOOL        1
#define QJS_TAG_NULL        2
#define QJS_TAG_UNDEFINED   3
#define QJS_TAG_EXCEPTION   6
#define QJS_TAG_FLOAT64     8

#define QJS_CLASS_ARRAY         2
#define QJS_CLASS_INT32_ARRAY   27
#define QJS_CLASS_FLOAT64_ARRAY 33

/* Verified via _Static_assert in quickjs.c */
#define QJS_OFF_SF_CUR_PC       48
#define QJS_OFF_SF_CUR_SP       64
#define QJS_OFF_SF_JIT_RET      72
#define QJS_OFF_SF_JIT_THIS     88
#define QJS_OFF_SF_JIT_VREFS    104

#define QJS_OFF_VR_PVALUE       24  /* JSVarRef.pvalue */

#define QJS_OFF_OBJ_FLAGS2      5   /* byte containing fast_array (bit 3) */
#define QJS_OBJ_FAST_ARRAY_MASK (1u << 3)
#define QJS_OFF_OBJ_CLASS_ID    6   /* uint16_t class_id */
#define QJS_OFF_OBJ_SHAPE       24  /* JSShape *shape */
#define QJS_OFF_OBJ_PROP        32  /* JSProperty *prop */
#define QJS_OFF_OBJ_ARRAY_PTR   56  /* u.array.u.ptr */
#define QJS_OFF_OBJ_ARRAY_COUNT 64  /* u.array.count */

#define QJS_OFF_SHAPE_ID        24  /* uint64_t shape_id */

#define QJS_IC_SLOTS_JIT        4

typedef struct QjsJitIcEntry {
    uint64_t shape_id;
    uint64_t proto_epoch;
    void *holder;
    uint32_t prop_idx;
    uint32_t _pad;
} QjsJitIcEntry;

typedef struct QjsJitIc {
    QjsJitIcEntry entries[QJS_IC_SLOTS_JIT];
    uint32_t atom;
    uint32_t next_pc_off;
    uint8_t next_evict;
} QjsJitIc;

/* Patch symbol kinds emitted by gen_stencils.py */
typedef enum QjsPatchKind {
    QJS_PATCH_NEXT = 0,       /* PC32 to next stencil */
    QJS_PATCH_TARGET,         /* PC32 to branch target stencil */
    QJS_PATCH_IMM32_0,        /* 32-bit immediate #0 */
    QJS_PATCH_IMM32_1,        /* 32-bit immediate #1 */
    QJS_PATCH_IMM64_0,        /* 64-bit immediate #0 (pointer / shape_id / proto_epoch ptr) */
    QJS_PATCH_IMM64_1,        /* 64-bit immediate #1 */
    QJS_PATCH_HELPER_0,       /* 64-bit C helper function pointer #0 */
    QJS_PATCH_HELPER_1,       /* 64-bit C helper function pointer #1 */
} QjsPatchKind;

typedef enum QjsRelocType {
    QJS_RELOC_ABS64 = 1,      /* R_X86_64_64 */
    QJS_RELOC_PC32  = 2,      /* R_X86_64_PC32 / R_X86_64_PLT32 */
    QJS_RELOC_ABS32 = 3,      /* R_X86_64_32 / R_X86_64_32S */
} QjsRelocType;

typedef struct QjsStencilPatch {
    uint16_t offset;
    uint8_t kind;
    uint8_t reloc_type;
    int32_t addend;
} QjsStencilPatch;

typedef struct QjsStencilDesc {
    const uint8_t *code;
    uint16_t size;
    uint16_t fallthrough_size; /* size with trailing jmp _QJS_NEXT stripped (== size if none) */
    const QjsStencilPatch *patches;
    uint8_t patch_count;
} QjsStencilDesc;

/* Helper table indices */
enum QjsJitHelperId {
    QJS_H_FREE_VALUE = 0,
    QJS_H_ADD_SLOW,
    QJS_H_SUB_SLOW,
    QJS_H_MUL_SLOW,
    QJS_H_DIV_SLOW,
    QJS_H_MOD_SLOW,
    QJS_H_BIT_SHL_SLOW,
    QJS_H_BIT_SAR_SLOW,
    QJS_H_BIT_SHR_SLOW,
    QJS_H_BIT_AND_SLOW,
    QJS_H_BIT_OR_SLOW,
    QJS_H_BIT_XOR_SLOW,
    QJS_H_BIT_NOT_SLOW,
    QJS_H_NEG_SLOW,
    QJS_H_INC_SLOW,
    QJS_H_DEC_SLOW,
    QJS_H_LT_SLOW,
    QJS_H_LTE_SLOW,
    QJS_H_GT_SLOW,
    QJS_H_GTE_SLOW,
    QJS_H_EQ_SLOW,
    QJS_H_NEQ_SLOW,
    QJS_H_STRICT_EQ_SLOW,
    QJS_H_TO_BOOL_SLOW,
    QJS_H_GET_FIELD_SLOW,
    QJS_H_GET_FIELD2_SLOW,
    QJS_H_PUT_FIELD_SLOW,
    QJS_H_GET_ARRAY_EL_SLOW,
    QJS_H_PUT_ARRAY_EL_SLOW,
    QJS_H_GET_LENGTH_SLOW,
    QJS_H_CALL,
    QJS_H_CALL_METHOD,
    QJS_H_POLL_INTERRUPT,
    QJS_H_COUNT
};

#endif /* QJS_JIT_ABI_H */
