/* Experimental shared arrays. The isolate owns a non-extensible exotic
   object; only a native storage handle crosses a structured-clone boundary.
   The intrusive list is weak. The finalizer unlinks before releasing the
   owner, so an echo reuses a live local wrapper without retaining it. */
typedef struct {
    struct list_head link;
    uint64_t id;
    uint32_t length;
    JSValue object, owner, access;
} LexeSharedArray;

static void shared_array_finalizer(JSRuntime *rt, JSValue obj)
{
    LexeSharedArray *a = JS_GetOpaque(obj, rt->shared_array_class);
    if (!a)
        return;
    list_del(&a->link);
    JS_FreeValueRT(rt, a->access);
    JS_FreeValueRT(rt, a->owner);
    js_free_rt(rt, a);
}

static void shared_array_mark(JSRuntime *rt, JSValueConst obj, JS_MarkFunc *mark)
{
    LexeSharedArray *a = JS_GetOpaque(obj, rt->shared_array_class);
    if (a) {
        JS_MarkValue(rt, a->owner, mark);
        JS_MarkValue(rt, a->access, mark);
    }
}

static bool shared_index(LexeSharedArray *a, JSAtom prop)
{
    return __JS_AtomIsTaggedInt(prop) && __JS_AtomToUInt32(prop) < a->length;
}

static int shared_array_get(JSContext *ctx, JSPropertyDescriptor *desc,
                            JSValueConst obj, JSAtom prop)
{
    LexeSharedArray *a = JS_GetOpaque(obj, ctx->rt->shared_array_class);
    if (prop != JS_ATOM_length && !shared_index(a, prop))
        return false;
    if (desc) {
        desc->getter = desc->setter = JS_UNDEFINED;
        if (prop == JS_ATOM_length) {
            desc->flags = 0;
            desc->value = js_int32(a->length);
        } else {
            JSValue args[2] = { obj, js_int32(__JS_AtomToUInt32(prop)) };
            desc->flags = JS_PROP_WRITABLE | JS_PROP_ENUMERABLE;
            desc->value = JS_Call(ctx, a->access, JS_UNDEFINED, 2, args);
            if (JS_IsException(desc->value))
                return -1;
        }
    }
    return true;
}

static int shared_array_names(JSContext *ctx, JSPropertyEnum **tab, uint32_t *len,
                              JSValueConst obj)
{
    LexeSharedArray *a = JS_GetOpaque(obj, ctx->rt->shared_array_class);
    JSPropertyEnum *keys = js_malloc(ctx, (a->length + 1) * sizeof(*keys));
    uint32_t i;
    if (!keys)
        return -1;
    for (i = 0; i < a->length; i++) {
        keys[i].atom = __JS_AtomFromUInt32(i);
        keys[i].is_enumerable = true;
    }
    keys[i].atom = JS_ATOM_length;
    keys[i].is_enumerable = false;
    *tab = keys;
    *len = i + 1;
    return 0;
}

static int shared_array_delete(JSContext *ctx, JSValueConst obj, JSAtom prop)
{
    LexeSharedArray *a = JS_GetOpaque(obj, ctx->rt->shared_array_class);
    return prop != JS_ATOM_length && !shared_index(a, prop);
}

static int shared_array_define(JSContext *ctx, JSValueConst obj, JSAtom prop,
                               JSValueConst val, JSValueConst getter,
                               JSValueConst setter, int flags)
{
    LexeSharedArray *a = JS_GetOpaque(obj, ctx->rt->shared_array_class);
    bool indexed = shared_index(a, prop);
    if ((!indexed && prop != JS_ATOM_length) ||
        (flags & (JS_PROP_HAS_GET | JS_PROP_HAS_SET | JS_PROP_CONFIGURABLE)) ||
        ((flags & JS_PROP_HAS_WRITABLE) && !!(flags & JS_PROP_WRITABLE) != indexed) ||
        ((flags & JS_PROP_HAS_ENUMERABLE) && !!(flags & JS_PROP_ENUMERABLE) != indexed))
        return JS_ThrowTypeErrorOrFalse(ctx, flags, "Cannot redefine SharedArray property");
    if (flags & JS_PROP_HAS_VALUE) {
        if (indexed) {
            JSValue args[3] = { obj, js_int32(__JS_AtomToUInt32(prop)), val };
            JSValue result = JS_Call(ctx, a->access, JS_UNDEFINED, 3, args);
            if (JS_IsException(result))
                return -1;
            JS_FreeValue(ctx, result);
        } else if (!js_same_value(ctx, val, js_int32(a->length))) {
            return JS_ThrowTypeErrorOrFalse(ctx, flags, "Cannot set SharedArray length");
        }
    }
    return true;
}

static JSClassExoticMethods shared_array_exotic = {
    .get_own_property = shared_array_get,
    .get_own_property_names = shared_array_names,
    .delete_property = shared_array_delete,
    .define_own_property = shared_array_define,
};

JSValue JS_FindSharedArrayObject(JSContext *ctx, uint64_t id)
{
    JSRuntime *rt = ctx->rt;
    struct list_head *el;
    if (rt->shared_array_class) {
        list_for_each(el, &rt->shared_array_objects) {
            LexeSharedArray *a = list_entry(el, LexeSharedArray, link);
            if (a->id == id && JS_IsLiveObject(rt, a->object))
                return js_dup(a->object);
        }
    }
    return JS_UNDEFINED;
}

JSValue JS_SharedArrayOwner(JSContext *ctx, JSValueConst obj)
{
    JSClassID cls = ctx->rt->shared_array_class;
    LexeSharedArray *a = cls ? JS_GetOpaque(obj, cls) : NULL;
    return a ? js_dup(a->owner) : JS_UNDEFINED;
}

JSValue JS_NewSharedArrayObject(JSContext *ctx, uint64_t id, uint32_t len,
                                JSValueConst owner, JSValueConst access)
{
    static const JSClassDef def = {
        .class_name = "SharedArray",
        .finalizer = shared_array_finalizer,
        .gc_mark = shared_array_mark,
        .exotic = &shared_array_exotic,
    };
    JSRuntime *rt = ctx->rt;
    LexeSharedArray *a;
    JSValue obj;
    if (len > (1u << 26))
        return JS_ThrowRangeError(ctx, "SharedArray length out of range");
    if (!rt->shared_array_class) {
        JSClassID cls = 0;
        JS_NewClassID(rt, &cls);
        if (JS_NewClass(rt, cls, &def) < 0)
            return JS_ThrowOutOfMemory(ctx);
        rt->shared_array_class = cls;
        init_list_head(&rt->shared_array_objects);
    }
    obj = JS_NewObjectProtoClass(ctx, JS_NULL, rt->shared_array_class);
    if (JS_IsException(obj))
        return obj;
    a = js_malloc(ctx, sizeof(*a));
    if (!a) {
        JS_FreeValue(ctx, obj);
        return JS_EXCEPTION;
    }
    a->object = obj;
    a->id = id;
    a->length = len;
    a->owner = js_dup(owner);
    a->access = js_dup(access);
    list_add(&a->link, &rt->shared_array_objects);
    JS_SetOpaque(obj, a);
    JS_VALUE_GET_OBJ(obj)->extensible = false;
    return obj;
}
