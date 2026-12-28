/* Startup snapshots store source, property descriptors and integer references.
 * Recompile the root function without calling it. No opcodes, pointer values,
 * class ids or allocation sizes from the snapshot are used to create functions.
 * The root pins its constant pool for the entire synchronous traversal. */
typedef struct LexeSnapshot {
    JSObjectList codes, cells;
    bool restore;
} LexeSnapshot;

static JSValue snapshot_describe(JSContext *ctx, LexeSnapshot *s, JSValueConst fn)
{
    JSFunctionBytecode *b = JS_GetFunctionBytecode(fn);
    JSObject *p;
    JSValue out;
    int i, id;
    if (!b || (id = js_object_list_find(ctx, &s->codes, (JSObject *)b)) < 0)
        return JS_UNDEFINED;
    p = JS_VALUE_GET_OBJ(fn);
    out = JS_NewArray(ctx);
    if (JS_IsException(out))
        return out;
    if (JS_DefinePropertyValueUint32(ctx, out, 0, JS_NewInt32(ctx, id), JS_PROP_C_W_E) < 0 ||
        JS_DefinePropertyValueUint32(ctx, out, 1, JS_NewBool(ctx, p->is_constructor), JS_PROP_C_W_E) < 0 ||
        JS_DefinePropertyValueUint32(ctx, out, 2, p->u.func.home_object ?
            js_dup(JS_MKPTR(JS_TAG_OBJECT, p->u.func.home_object)) : JS_NULL, JS_PROP_C_W_E) < 0)
        goto fail;
    for (i = 0; i < b->closure_var_count; i++) {
        JSVarRef *cell = p->u.func.var_refs[i];
        JSValue v = *cell->pvalue;
        if (JS_IsUninitialized(v)) {
            JS_ThrowTypeError(ctx, "cannot snapshot an uninitialized binding");
            goto fail;
        }
        id = js_object_list_find(ctx, &s->cells, (JSObject *)cell);
        if (id < 0) {
            id = s->cells.object_count;
            if (js_object_list_add(ctx, &s->cells, (JSObject *)cell))
                goto fail;
            cell->header.ref_count++;
        }
        if (JS_DefinePropertyValueUint32(ctx, out, 3 + 2 * i, JS_NewInt32(ctx, id), JS_PROP_C_W_E) < 0 ||
            JS_DefinePropertyValueUint32(ctx, out, 4 + 2 * i, js_dup(v), JS_PROP_C_W_E) < 0)
            goto fail;
    }
    return out;
 fail:
    JS_FreeValue(ctx, out);
    return JS_EXCEPTION;
}

static int snapshot_index(JSValueConst v)
{
    if (JS_VALUE_GET_TAG(v) == JS_TAG_INT)
        return JS_VALUE_GET_INT(v);
    if (JS_VALUE_GET_NORM_TAG(v) == JS_TAG_FLOAT64) {
        double d = JS_VALUE_GET_FLOAT64(v);
        if (d >= 0 && d <= INT_MAX && d == (int)d)
            return (int)d;
    }
    return -1;
}

/* Allocate detached cells before filling them. Multiple closures referring to
 * the same binding must continue to share writes, including recursive cycles. */
static JSValue snapshot_closure(JSContext *ctx, LexeSnapshot *s, int argc, JSValueConst *argv)
{
    JSFunctionBytecode *b;
    JSObject *p;
    JSValue fn;
    int i, id = snapshot_index(argv[0]);
    if (id < 0 || id >= s->codes.object_count || !JS_IsBool(argv[1]))
        return JS_ThrowTypeError(ctx, "invalid snapshot function %d (table size %d, constructor tag %d)",
                                 id, s->codes.object_count, JS_VALUE_GET_NORM_TAG(argv[1]));
    b = (JSFunctionBytecode *)s->codes.object_tab[id].obj;
    if (argc - 2 != b->closure_var_count)
        return JS_ThrowTypeError(ctx, "snapshot closure size mismatch");
    fn = JS_NewObjectClass(ctx, func_kind_to_class_id[b->func_kind]);
    if (JS_IsException(fn))
        return fn;
    p = JS_VALUE_GET_OBJ(fn);
    p->u.func.function_bytecode = b;
    b->header.ref_count++;
    p->u.func.home_object = NULL;
    p->u.func.var_refs = NULL;
    p->is_constructor = JS_VALUE_GET_BOOL(argv[1]) && b->func_kind == JS_FUNC_NORMAL;
    if (b->closure_var_count) {
        p->u.func.var_refs = js_mallocz(ctx, sizeof(JSVarRef *) * b->closure_var_count);
        if (!p->u.func.var_refs)
            goto fail;
    }
    for (i = 0; i < b->closure_var_count; i++) {
        JSVarRef *cell;
        id = snapshot_index(argv[i + 2]);
        if (id < 0 || id > s->cells.object_count) {
            JS_ThrowTypeError(ctx, "invalid snapshot binding");
            goto fail;
        }
        if (id == s->cells.object_count) {
            cell = js_create_var_ref(ctx, true);
            if (!cell)
                goto fail;
            if (js_object_list_add(ctx, &s->cells, (JSObject *)cell)) {
                free_var_ref(ctx->rt, cell);
                goto fail;
            }
        } else {
            cell = (JSVarRef *)s->cells.object_tab[id].obj;
        }
        cell->header.ref_count++;
        p->u.func.var_refs[i] = cell;
    }
    return fn;
 fail:
    JS_FreeValue(ctx, fn);
    return JS_EXCEPTION;
}

static JSValue snapshot_operation(JSContext *ctx, JSValueConst this_val, int argc,
                                  JSValueConst *argv)
{
    LexeSnapshot *s = ctx->snapshot;
    int op;
    if (!s || argc < 2)
        return JS_ThrowTypeError(ctx, "inactive snapshot codec");
    op = snapshot_index(argv[0]);
    if (!s->restore) {
        if (op == 0)
            return snapshot_describe(ctx, s, argv[1]);
    } else if (argc >= 3) {
        if (op == 1)
            return snapshot_closure(ctx, s, argc - 1, argv + 1);
        if (op == 2) {
            int id = snapshot_index(argv[1]);
            if (id >= 0 && id < s->cells.object_count) {
                JSVarRef *cell = (JSVarRef *)s->cells.object_tab[id].obj;
                set_value(ctx, &cell->value, js_dup(argv[2]));
                return JS_UNDEFINED;
            }
        }
        if (op == 3 && JS_IsObject(argv[2])) {
            JSFunctionBytecode *b = JS_GetFunctionBytecode(argv[1]);
            if (b && js_object_list_find(ctx, &s->codes, (JSObject *)b) >= 0) {
                js_method_set_home_object(ctx, argv[1], argv[2]);
                return JS_UNDEFINED;
            }
        }
    }
    return JS_ThrowTypeError(ctx, "invalid snapshot operation");
}

JSValue JS_WithSnapshotCodec(JSContext *ctx, JSValueConst entry, bool restore,
                             JSValueConst callback)
{
    LexeSnapshot s = { .restore = restore };
    JSFunctionBytecode *root = JS_GetFunctionBytecode(entry);
    JSValue op, ret = JS_EXCEPTION;
    int i, j;
    if (!root || ctx->snapshot)
        return JS_ThrowTypeError(ctx, "invalid startup snapshot entry");
    /* JSObjectList compares opaque addresses, never dereferencing them. The
       traversal order is stable for two compilations of the same source. */
    if (js_object_list_add(ctx, &s.codes, (JSObject *)root))
        goto done;
    for (i = 0; i < s.codes.object_count; i++) {
        JSFunctionBytecode *b = (JSFunctionBytecode *)s.codes.object_tab[i].obj;
        for (j = 0; j < b->cpool_count; j++) {
            JSValue v = b->cpool[j];
            if (JS_VALUE_GET_TAG(v) == JS_TAG_FUNCTION_BYTECODE &&
                js_object_list_add(ctx, &s.codes, JS_VALUE_GET_PTR(v)))
                goto done;
        }
    }
    op = JS_NewCFunction(ctx, snapshot_operation, "snapshot", 2);
    if (!JS_IsException(op)) {
        ctx->snapshot = &s;
        ret = JS_Call(ctx, callback, JS_UNDEFINED, 1, &op);
        ctx->snapshot = NULL;
        JS_FreeValue(ctx, op);
    }
 done:
    for (i = 0; i < s.cells.object_count; i++)
        free_var_ref(ctx->rt, (JSVarRef *)s.cells.object_tab[i].obj);
    js_object_list_end(ctx, &s.cells);
    js_object_list_end(ctx, &s.codes);
    return ret;
}
