/* Lexe heap graph bridge. Included in quickjs.c so no engine layouts escape. */
/* event: 0 node, 1 labelled edge, 2 GC reference-count edge, 3 explicit root.
 * kind uses Chrome's node/edge enums. Visitors copy borrowed strings immediately.
 * No JS evaluation, getters, or refcount mutation is permitted here. */
typedef void LexeHeapVisitor(void *, int, uintptr_t, uintptr_t, int,
                             const char *, size_t, int);

/* Resolve native wrapper display names through data properties only. */
static const char *lexe_heap_class_name(JSRuntime *rt, JSObject *p, char *name, int size)
{
    JS_AtomGetStrRT(rt, name, size, rt->class_array[p->class_id].class_name);
    JSObject *constructor = p;
    JSProperty *property;
    JSShapeProperty *shape;
    if (!strcmp(name, "RustClass")) {
        if (!p->shape->proto) return name;
        shape = find_own_property(&property, p->shape->proto, JS_ATOM_constructor);
        if (!shape || (shape->flags & JS_PROP_TMASK) || !JS_IsObject(property->u.value)) return name;
        constructor = JS_VALUE_GET_OBJ(property->u.value);
    } else if (strcmp(name, "RustFunction")) {
        return name;
    }
    shape = find_own_property(&property, constructor, JS_ATOM_name);
    if (shape && !(shape->flags & JS_PROP_TMASK) && JS_VALUE_GET_TAG(property->u.value) == JS_TAG_STRING) {
        JSString *text = JS_VALUE_GET_STRING(property->u.value);
        if (text->len) {
            if (text->is_wide_char) utf8_encode_buf16(name, size, str16(text), text->len);
            else utf8_encode_buf8(name, size, str8(text), text->len);
        }
    }
    return name;
}

static void lexe_heap_emit(JSRuntime *rt, int event, const void *from,
                           const void *to, int kind, const char *name,
                           size_t size, int refs)
{
    ((LexeHeapVisitor *)rt->lexe_heap_visitor)(rt->lexe_heap_opaque, event,
        (uintptr_t)from, (uintptr_t)to, kind, name, size, refs);
}

static void lexe_heap_mark(JSRuntime *rt, JSGCObjectHeader *child)
{
    lexe_heap_emit(rt, 2, (void *)rt->lexe_heap_parent, child, rt->lexe_heap_weak_mark ? 6 : 3,
                   rt->lexe_heap_weak_mark ? "WeakMap conditional value" : "GC reference", 0, 0);
}

static void lexe_heap_value(JSRuntime *rt, const void *owner, JSValueConst v,
                            int edge_kind, const char *name)
{
    int tag = JS_VALUE_GET_TAG(v);
    if (tag == JS_TAG_OBJECT || tag == JS_TAG_FUNCTION_BYTECODE) {
        lexe_heap_emit(rt, 1, owner, JS_VALUE_GET_PTR(v), edge_kind, name, 0, 0);
    } else if (tag == JS_TAG_STRING_ROPE) {
        JSStringRope *rope = JS_VALUE_GET_PTR(v);
        lexe_heap_emit(rt, 0, rope, NULL, 10, "(concatenated string)", sizeof(*rope), -1);
        lexe_heap_emit(rt, 1, owner, rope, edge_kind, name, 0, 0);
        lexe_heap_value(rt, rope, rope->left, 3, "left");
        lexe_heap_value(rt, rope, rope->right, 3, "right");
    } else if (tag == JS_TAG_BIG_INT) {
        JSBigInt *number = JS_VALUE_GET_PTR(v);
        lexe_heap_emit(rt, 0, number, NULL, 13, "BigInt", sizeof(*number) + number->len * sizeof(js_limb_t), -1);
        lexe_heap_emit(rt, 1, owner, number, edge_kind, name, 0, 0);
    } else if (tag == JS_TAG_SYMBOL) {
        JSString *symbol = JS_VALUE_GET_PTR(v);
        lexe_heap_emit(rt, 0, symbol, NULL, 12, "Symbol", sizeof(*symbol) + ((size_t)symbol->len << symbol->is_wide_char), -1);
        lexe_heap_emit(rt, 1, owner, symbol, edge_kind, name, 0, 0);
    } else if (tag == JS_TAG_STRING) {
        JSString *s = JS_VALUE_GET_STRING(v);
        char text[256];
        /* Bounded display value; memory size still includes the full string. */
        if (s->is_wide_char) utf8_encode_buf16(text, sizeof(text), str16(s), s->len);
        else utf8_encode_buf8(text, sizeof(text), str8(s), s->len);
        size_t size = sizeof(*s);
        if (s->kind == JS_STRING_KIND_NORMAL) size += ((size_t)s->len << s->is_wide_char) + 1;
        lexe_heap_emit(rt, 0, s, NULL, 2, text, size, -1);
        lexe_heap_emit(rt, 1, owner, s, edge_kind, name, 0, 0);
        if (s->kind == JS_STRING_KIND_SLICE) {
            JSStringSlice *slice = (void *)&s[1];
            lexe_heap_value(rt, s, JS_MKPTR(JS_TAG_STRING, slice->parent), 3, "parent");
        }
    }
}

JS_EXTERN void JS_LexeSetFreeObserver(JSRuntime *rt,
                                      void (*observer)(JSRuntime *, void *, size_t))
{
    rt->lexe_free_observer = observer;
}

JS_EXTERN int JS_LexeVisitHeap(JSRuntime *rt, LexeHeapVisitor *visitor, void *opaque)
{
    struct list_head *el;
    if (rt->lexe_heap_visitor) return -1;
    rt->lexe_heap_visitor = visitor;
    rt->lexe_heap_opaque = opaque;
    list_for_each(el, &rt->gc_obj_list) {
        JSGCObjectHeader *h = list_entry(el, JSGCObjectHeader, link);
        char name[256];
        const char *label = "QuickJS internal";
        size_t size = sizeof(*h);
        int kind = 0; /* hidden */
        switch (h->gc_obj_type) {
        case JS_GC_OBJ_TYPE_JS_OBJECT: {
            JSObject *p = (void *)h;
            label = lexe_heap_class_name(rt, p, name, sizeof(name));
            kind = js_class_has_bytecode(p->class_id) ? 5 : p->class_id == JS_CLASS_ARRAY ? 1 : 3;
            size = sizeof(*p) + (size_t)p->shape->prop_size * sizeof(JSProperty);
            if (js_class_has_bytecode(p->class_id))
                size += p->u.func.function_bytecode->closure_var_count * sizeof(JSVarRef *);
            if ((p->class_id == JS_CLASS_ARRAY_BUFFER || p->class_id == JS_CLASS_SHARED_ARRAY_BUFFER) && p->u.array_buffer)
                size += sizeof(JSArrayBuffer);
            if (p->class_id >= JS_CLASS_UINT8C_ARRAY && p->class_id <= JS_CLASS_DATAVIEW && p->u.typed_array)
                size += sizeof(JSTypedArray);
            if (p->class_id == JS_CLASS_MAP || p->class_id == JS_CLASS_SET || p->class_id == JS_CLASS_WEAKMAP || p->class_id == JS_CLASS_WEAKSET) {
                JSMapState *state = p->u.map_state;
                if (state) {
                    struct list_head *entry;
                    size += sizeof(*state) + state->hash_size * sizeof(struct list_head);
                    list_for_each(entry, &state->records) size += sizeof(JSMapRecord);
                }
            }
            if (p->fast_array && (p->class_id == JS_CLASS_ARRAY || p->class_id == JS_CLASS_ARGUMENTS))
                size += (size_t)p->u.array.u1.size * sizeof(JSValue);
            break;
        }
        case JS_GC_OBJ_TYPE_FUNCTION_BYTECODE:
            {
            JSFunctionBytecode *b = (void *)h;
            label = "Function bytecode"; kind = 4; size = sizeof(*b) + b->byte_code_len;
            if (b->vardefs) size += (b->arg_count + b->var_count) * sizeof(*b->vardefs);
            if (b->cpool) size += b->cpool_count * sizeof(*b->cpool);
            if (b->closure_var) size += b->closure_var_count * sizeof(*b->closure_var);
            if (b->source) size += b->source_len + 1;
            if (b->pc2line_buf) size += b->pc2line_len;
            break;
            }
        case JS_GC_OBJ_TYPE_SHAPE:
            {
            JSShape *sh = (void *)h;
            label = "Shape"; size = get_shape_size(sh->prop_hash_mask + 1, sh->prop_size); break;
            }
        case JS_GC_OBJ_TYPE_VAR_REF:
            label = "Closure variable"; size = sizeof(JSVarRef); break;
        case JS_GC_OBJ_TYPE_JS_CONTEXT:
            label = "Context"; size = sizeof(JSContext); break;
        case JS_GC_OBJ_TYPE_ASYNC_FUNCTION:
            label = "Async function state"; size = sizeof(JSAsyncFunctionData); break;
        }
        lexe_heap_emit(rt, 0, h, NULL, kind, label, size, h->ref_count);
    }
    list_for_each(el, &rt->gc_obj_list) {
        JSGCObjectHeader *h = list_entry(el, JSGCObjectHeader, link);
        rt->lexe_heap_parent = (uintptr_t)h;
        mark_children(rt, h, lexe_heap_mark);
        if (h->gc_obj_type == JS_GC_OBJ_TYPE_JS_OBJECT) {
            JSObject *p = (void *)h;
            for (int i = 0; i < p->shape->prop_count; i++) {
                JSShapeProperty *prop = &p->shape->prop[i];
                if (!prop->atom) continue;
                char label[256];
                JS_AtomGetStrRT(rt, label, sizeof(label), prop->atom);
                if (!(prop->flags & JS_PROP_TMASK))
                    lexe_heap_value(rt, p, p->prop[i].u.value, 2, label);
                else if ((prop->flags & JS_PROP_TMASK) == JS_PROP_VARREF)
                    lexe_heap_emit(rt, 1, p, p->prop[i].u.var_ref, 0, label, 0, 0);
            }
            if (p->shape->proto)
                lexe_heap_emit(rt, 1, p, p->shape->proto, 3, "__proto__", 0, 0);
            if (p->fast_array && (p->class_id == JS_CLASS_ARRAY || p->class_id == JS_CLASS_ARGUMENTS)) {
                for (uint32_t i = 0; i < p->u.array.count; i++) {
                    char label[32]; snprintf(label, sizeof(label), "%u", i);
                    lexe_heap_value(rt, p, p->u.array.u.values[i], 1, label);
                }
            }
            if (p->class_id == JS_CLASS_MAP || p->class_id == JS_CLASS_SET || p->class_id == JS_CLASS_WEAKMAP || p->class_id == JS_CLASS_WEAKSET) {
                JSMapState *s = p->u.map_state;
                struct list_head *entry;
                list_for_each(entry, &s->records) {
                    JSMapRecord *r = list_entry(entry, JSMapRecord, link);
                    if (!r->empty) {
                        lexe_heap_value(rt, p, r->key, s->is_weak ? 6 : 3, "key");
                        lexe_heap_value(rt, p, r->value, s->is_weak ? 6 : 3, "value");
                    }
                }
            }
            if (p->class_id == JS_CLASS_WEAK_REF) {
                JSWeakRefData *w = p->u.opaque;
                if (w && w != &js_weakref_sentinel)
                    lexe_heap_value(rt, p, w->target, 6, "target");
            }
            if (p->class_id == JS_CLASS_ARRAY_BUFFER || p->class_id == JS_CLASS_SHARED_ARRAY_BUFFER) {
                JSArrayBuffer *b = p->u.array_buffer;
                if (b && b->data && !b->detached) {
                    lexe_heap_emit(rt, 0, b->data, NULL, 8, "ArrayBuffer backing store", b->byte_length, -1);
                    lexe_heap_emit(rt, 1, p, b->data, 3, "backing store", 0, 0);
                }
            }
            if (js_class_has_bytecode(p->class_id)) {
                JSFunctionBytecode *b = p->u.func.function_bytecode;
                for (int i = 0; i < b->closure_var_count; i++) {
                    char label[256];
                    JS_AtomGetStrRT(rt, label, sizeof(label), b->closure_var[i].var_name);
                    lexe_heap_emit(rt, 1, p, p->u.func.var_refs[i], 0, label, 0, 0);
                }
            }
        } else if (h->gc_obj_type == JS_GC_OBJ_TYPE_VAR_REF) {
            JSVarRef *v = (void *)h;
            lexe_heap_value(rt, v, *v->pvalue, 3, "value");
        } else if (h->gc_obj_type == JS_GC_OBJ_TYPE_FUNCTION_BYTECODE) {
            JSFunctionBytecode *b = (void *)h;
            for (int i = 0; i < b->cpool_count; i++)
                lexe_heap_value(rt, b, b->cpool[i], 3, "constant");
        } else if (h->gc_obj_type == JS_GC_OBJ_TYPE_JS_CONTEXT) {
            JSContext *ctx = (void *)h;
            lexe_heap_value(rt, ctx, ctx->global_obj, 3, "global");
            lexe_heap_value(rt, ctx, ctx->global_var_obj, 3, "global variables");
        }
    }
    lexe_heap_emit(rt, 0, rt, NULL, 9, "(runtime roots)", sizeof(*rt), 1);
    list_for_each(el, &rt->job_list) {
        JSJobEntry *job = list_entry(el, JSJobEntry, link);
        for (int i = 0; i < job->argc; i++)
            lexe_heap_value(rt, rt, job->argv[i], 3, "pending job argument");
    }
    list_for_each(el, &rt->context_list) {
        JSContext *ctx = list_entry(el, JSContext, link);
        struct list_head *module_el;
        list_for_each(module_el, &ctx->loaded_modules) {
            JSModuleDef *m = list_entry(module_el, JSModuleDef, link);
            char label[1024];
            JS_AtomGetStrRT(rt, label, sizeof(label), m->module_name);
            lexe_heap_emit(rt, 0, m, NULL, 0, label, sizeof(*m), -1);
            lexe_heap_emit(rt, 1, ctx, m, 3, "module", 0, 0);
            lexe_heap_value(rt, m, m->module_ns, 3, "namespace");
            lexe_heap_value(rt, m, m->func_obj, 3, "function");
            lexe_heap_value(rt, m, m->meta_obj, 3, "import.meta");
            lexe_heap_value(rt, m, m->promise, 3, "evaluation promise");
            for (int i = 0; i < m->export_entries_count; i++) {
                JSExportEntry *e = &m->export_entries[i];
                if (e->export_type == JS_EXPORT_TYPE_LOCAL && e->u.local.var_ref) {
                    JS_AtomGetStrRT(rt, label, sizeof(label), e->export_name);
                    lexe_heap_value(rt, m, *e->u.local.var_ref->pvalue, 2, label);
                }
            }
        }
    }
    for (JSStackFrame *sf = rt->current_stack_frame; sf; sf = sf->prev_frame) {
        lexe_heap_value(rt, rt, sf->cur_func, 3, "stack function");
        for (int i = 0; i < sf->arg_count; i++)
            lexe_heap_value(rt, rt, sf->arg_buf[i], 3, "stack argument");
        if (JS_IsObject(sf->cur_func)) {
            JSObject *p = JS_VALUE_GET_OBJ(sf->cur_func);
            if (js_class_has_bytecode(p->class_id) && sf->var_buf) {
                JSFunctionBytecode *b = p->u.func.function_bytecode;
                for (int i = 0; i < b->var_count; i++)
                    lexe_heap_value(rt, rt, sf->var_buf[i], 3, "stack local");
            }
        }
    }
    rt->lexe_heap_visitor = NULL;
    rt->lexe_heap_opaque = NULL;
    return 0;
}

static void lexe_notify_alloc(JSRuntime *rt, void *ptr, size_t size)
{
    if (rt->lexe_alloc_observer && !rt->lexe_observer_busy && !rt->lexe_heap_visitor) {
        rt->lexe_observer_busy = true;
        rt->lexe_alloc_observer(rt, ptr, size);
        rt->lexe_observer_busy = false;
    }
}

JS_EXTERN void JS_LexeSetAllocObserver(JSRuntime *rt,
                                       void (*observer)(JSRuntime *, void *, size_t))
{
    rt->lexe_alloc_observer = observer;
}

typedef void LexeStackVisitor(void *, const char *, const char *, int, int);
JS_EXTERN void JS_LexeVisitStack(JSRuntime *rt, int depth, LexeStackVisitor *visitor, void *opaque)
{
    for (JSStackFrame *sf = rt->current_stack_frame; sf && depth-- > 0; sf = sf->prev_frame) {
        if (!JS_IsObject(sf->cur_func)) continue;
        JSObject *p = JS_VALUE_GET_OBJ(sf->cur_func);
        if (!js_class_has_bytecode(p->class_id)) continue;
        JSFunctionBytecode *b = p->u.func.function_bytecode;
        char name[256], file[1024];
        JS_AtomGetStrRT(rt, name, sizeof(name), b->func_name);
        JS_AtomGetStrRT(rt, file, sizeof(file), b->filename);
        int col = 1, line = b->line_num;
        if (sf->cur_pc && sf->cur_pc > b->byte_code_buf)
            line = find_line_num(b->realm, b, (uint32_t)(sf->cur_pc - b->byte_code_buf - 1), &col);
        visitor(opaque, name, file, line, col);
    }
}

JS_EXTERN void JS_LexeVisitObjectClasses(JSRuntime *rt,
                                         void (*visitor)(void *, const char *), void *opaque)
{
    struct list_head *el;
    list_for_each(el, &rt->gc_obj_list) {
        JSGCObjectHeader *h = list_entry(el, JSGCObjectHeader, link);
        if (h->gc_obj_type == JS_GC_OBJ_TYPE_JS_OBJECT) {
            JSObject *p = (void *)h;
            char name[256];
            visitor(opaque, lexe_heap_class_name(rt, p, name, sizeof(name)));
        }
    }
}

/* Only native inspection uses this array. Never expose live heap references
 * through the public v8.queryObjects interface. No JS execution or object
 * allocation is permitted while iterating the GC list. */
JSValue JS_QueryInstances(JSContext *ctx, JSValueConst proto, bool summary)
{
    JSRuntime *rt = ctx->rt;
    struct list_head *el;
    JSObject *target;
    JSValue result, *objects = NULL;
    int count = 0, capacity = 0, i;
    if (!JS_IsObject(proto))
        return JS_ThrowTypeError(ctx, "expected a prototype object");
    target = JS_VALUE_GET_OBJ(proto);
    JS_RunGC(rt);
    list_for_each(el, &rt->gc_obj_list) {
        JSGCObjectHeader *h = list_entry(el, JSGCObjectHeader, link);
        JSObject *obj, *p;
        if (h->gc_obj_type != JS_GC_OBJ_TYPE_JS_OBJECT)
            continue;
        obj = (void *)h;
        if (obj->class_id == JS_CLASS_PROXY)
            continue;
        for (p = obj->shape->proto; p; p = p->shape->proto) {
            if (p != target)
                continue;
            if (summary) {
                if (js_resize_array(ctx, (void **)&objects, sizeof(JSValue), &capacity, count + 1)) {
                    result = JS_EXCEPTION;
                    goto done;
                }
                objects[count] = js_dup(JS_MKPTR(JS_TAG_OBJECT, obj));
            }
            count++;
            break;
        }
    }
    if (!summary)
        return JS_NewInt32(ctx, count);
    result = JS_NewArray(ctx);
    if (!JS_IsException(result)) {
        for (i = 0; i < count; i++) {
            if (JS_DefinePropertyValueUint32(ctx, result, i, js_dup(objects[i]), JS_PROP_C_W_E) < 0) {
                JS_FreeValue(ctx, result);
                result = JS_EXCEPTION;
                break;
            }
        }
    }
 done:
    for (i = 0; i < count; i++)
        JS_FreeValue(ctx, objects[i]);
    js_free(ctx, objects);
    return result;
}
