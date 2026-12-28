pub use ::core::ffi::{c_char, c_int, c_uint, c_void};

pub type JSValueConst = JSValue;

pub const JS_NULL: JSValue = JS_MKVAL(JS_TAG_NULL, 0);
pub const JS_UNDEFINED: JSValue = JS_MKVAL(JS_TAG_UNDEFINED, 0);
pub const JS_FALSE: JSValue = JS_MKVAL(JS_TAG_BOOL, 0);
pub const JS_TRUE: JSValue = JS_MKVAL(JS_TAG_BOOL, 1);
pub const JS_EXCEPTION: JSValue = JS_MKVAL(JS_TAG_EXCEPTION, 0);
pub const JS_UNINITIALIZED: JSValue = JS_MKVAL(JS_TAG_UNINITIALIZED, 0);

#[inline]
pub unsafe fn JS_VALUE_HAS_REF_COUNT(v: JSValue) -> bool {
    JS_VALUE_GET_TAG(v) as c_uint >= JS_TAG_FIRST as c_uint
}

#[inline]
pub unsafe fn JS_IsNumber(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_INT || JS_TAG_IS_FLOAT64(tag)
}

#[inline]
pub unsafe fn JS_IsInt(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_INT
}

#[inline]
pub unsafe fn JS_IsBigInt(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_BIG_INT || tag == JS_TAG_SHORT_BIG_INT
}

#[inline]
pub unsafe fn JS_IsBool(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_BOOL
}

#[inline]
pub unsafe fn JS_IsNull(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_NULL
}

#[inline]
pub unsafe fn JS_IsUndefined(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_UNDEFINED
}

#[inline]
pub unsafe fn JS_IsException(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_EXCEPTION
}

#[inline]
pub unsafe fn JS_IsUninitialized(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_UNINITIALIZED
}

#[inline]
pub unsafe fn JS_IsString(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_STRING || tag == JS_TAG_STRING_ROPE
}

#[inline]
pub unsafe fn JS_IsSymbol(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_SYMBOL
}

#[inline]
pub unsafe fn JS_IsObject(v: JSValue) -> bool {
    let tag = JS_VALUE_GET_TAG(v);
    tag == JS_TAG_OBJECT
}

#[inline]
pub unsafe fn JS_ToCString(ctx: *mut JSContext, val: JSValue) -> *const c_char {
    // Type her can differ depending on architecture.
    #[allow(clippy::useless_conversion)]
    JS_ToCStringLen2(ctx, ptr::null_mut(), val, (false).into())
}
#[inline]
pub unsafe fn JS_ToCStringLen(
    ctx: *mut JSContext,
    plen: *mut usize,
    val: JSValue,
) -> *const c_char {
    // Type her can differ depending on architecture.
    #[allow(clippy::useless_conversion)]
    JS_ToCStringLen2(ctx, plen as _, val, (false).into())
}

#[inline]
pub fn JS_NewFloat64(d: f64) -> JSValue {
    union U {
        d: f64,
        u: u64,
    }

    let u = U { d };
    let val = d as i32;
    let t = U { d: val as f64 };
    /* -0 cannot be represented as integer, so we compare the bit
    representation */
    if unsafe { u.u == t.u } {
        JS_MKVAL(JS_TAG_INT, val)
    } else {
        __JS_NewFloat64(d)
    }
}

#[cfg(not(feature = "bindgen"))]
pub const JS_EVAL_FLAG_NO_RESOLVE: u32 = 1 << 8;

#[cfg(not(feature = "bindgen"))]
pub const JS_READ_OBJ_NO_RESOLVE: u32 = 1 << 4;

#[cfg(not(feature = "bindgen"))]
pub type JSGCHook = ::core::option::Option<
    unsafe extern "C" fn(rt: *mut JSRuntime, phase: c_int, flags: c_int, opaque: *mut c_void),
>;

#[cfg(not(feature = "bindgen"))]
pub type JSDynamicImportHook = ::core::option::Option<
    unsafe extern "C" fn(
        ctx: *mut JSContext,
        binding: JSValueConst,
        specifier: JSValueConst,
        attributes: JSValueConst,
        source_phase: bool,
        loader_ctx: *mut *mut JSContext,
        opaque: *mut c_void,
    ) -> JSValue,
>;

#[cfg(not(feature = "bindgen"))]
extern "C" {
    pub fn JS_SetWorkerMemoryLimit(rt: *mut JSRuntime, limit: size_t, interval: size_t);
    pub fn JS_SetNearHeapLimitCallback(
        rt: *mut JSRuntime,
        count: u32,
        cb: Option<unsafe extern "C" fn(*mut JSContext)>,
    );
    pub fn JS_WorkerHeapExhausted(rt: *mut JSRuntime) -> bool;
    pub fn JS_GetLastGCMallocSize(rt: *mut JSRuntime) -> size_t;
    pub fn JS_GetCurrentMallocSize(rt: *mut JSRuntime) -> size_t;
    pub fn JS_QueryInstances(ctx: *mut JSContext, proto: JSValueConst, summary: bool) -> JSValue;
    pub fn JS_SetTickHandler(
        rt: *mut JSRuntime,
        handler: Option<unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char, i32)>,
        release: Option<unsafe extern "C" fn(*mut c_void)>,
        opaque: *mut c_void,
        interval_us: u64,
    );
    pub fn JS_SetMathRandomSeed(ctx: *mut JSContext, seed: u64);
    pub fn JS_SetGCHook(rt: *mut JSRuntime, gc_hook: JSGCHook, opaque: *mut c_void);
    pub fn JS_CompilePrefixedScript(
        ctx: *mut JSContext,
        input: *const core::ffi::c_char,
        len: size_t,
        filename: *const core::ffi::c_char,
        prefix: size_t,
    ) -> JSValue;
    pub fn JS_CompileFunctionWrapper(
        ctx: *mut JSContext,
        input: *const core::ffi::c_char,
        len: size_t,
        filename: *const core::ffi::c_char,
        start: size_t,
        params_end: size_t,
        body_end: size_t,
    ) -> JSValue;
    pub fn JS_SetVMFunctionLocation(func: JSValueConst, line_offset: c_int, column_offset: c_int);
    pub fn JS_BindDynamicImport(func: JSValueConst, binding: JSValueConst);
    pub fn JS_SetDynamicImportHook(
        rt: *mut JSRuntime,
        cb: JSDynamicImportHook,
        opaque: *mut c_void,
    );
    pub fn JS_IsUnsettledImport(ctx: *mut JSContext, value: JSValue) -> bool;
    pub fn JS_ThrowUnsettledImport(ctx: *mut JSContext);
    pub fn JS_SetNextModuleScope(ctx: *mut JSContext, scope: i32);
    pub fn JS_SetNextModuleURL(ctx: *mut JSContext, url: *const c_char, len: size_t) -> c_int;
    pub fn JS_PreviewCollection(
        ctx: *mut JSContext,
        value: JSValueConst,
        pairs: *mut bool,
    ) -> JSValue;
    pub fn JS_HasStackSpace(rt: *mut JSRuntime, reserve: size_t) -> bool;
    pub fn JS_MarkIntrinsic(ctx: *mut JSContext, value: JSValueConst);
    pub fn JS_SetIntrinsicConstructors(ctx: *mut JSContext, ctors: JSValueConst);
    pub fn JS_SetLocalDateFormatter(ctx: *mut JSContext, value: JSValueConst);
    pub fn JS_SetTimeZoneOffsetHandler(
        rt: *mut JSRuntime,
        callback: Option<unsafe extern "C" fn(*mut JSContext, i64, bool) -> c_int>,
    );
    pub fn JS_SetDefaultAtomHashSeed(seed: u32);
    pub fn JS_GetAtomHashSeed(rt: *mut JSRuntime) -> u32;
    pub fn JS_SetModuleSourceLoader(ctx: *mut JSContext, loader: JSValueConst);
    pub fn JS_SetShadowRealm(ctx: *mut JSContext);
    pub fn JS_IsShadowRealm(ctx: *mut JSContext) -> bool;
    pub fn JS_SetCodegenFromStrings(ctx: *mut JSContext, allow: bool);
    pub fn JS_GetContextHostData(ctx: *mut JSContext) -> JSValue;
    pub fn JS_SetGlobalObject(ctx: *mut JSContext, global_obj: JSValue);
    pub fn JS_GetPendingModuleName(ctx: *mut JSContext, line: *mut c_int) -> JSValue;
    pub fn JS_SetDynamicImportTrace(ctx: *mut JSContext, observer: JSValueConst);
    pub fn JS_MarkPromiseHandled(ctx: *mut JSContext, promise: JSValueConst);
    pub fn JS_EnqueueHostJob(
        ctx: *mut JSContext,
        callback: JSValueConst,
        checkpoint: bool,
    ) -> c_int;
    pub fn JS_EndHostCallback(ctx: *mut JSContext);
    pub fn JS_ComputeRealmSizes(
        rt: *mut JSRuntime,
        realms: *const *mut JSContext,
        count: size_t,
        sizes: *mut i64,
    ) -> bool;
    pub fn JS_ComputeMemoryUsageWithBuffers(
        rt: *mut JSRuntime,
        usage: *mut JSMemoryUsage,
        visitor: Option<unsafe extern "C" fn(*mut core::ffi::c_void, *const u8, i64, bool, bool)>,
        opaque: *mut core::ffi::c_void,
    );
    pub fn JS_ExecutePendingJobForContext(rt: *mut JSRuntime, target_ctx: *mut JSContext) -> c_int;
    pub fn JS_SetMultipleResolveHandler(
        ctx: *mut JSContext,
        cb: Option<unsafe extern "C" fn(*mut JSContext, JSValue, JSValue, c_int)>,
    );
    pub fn JS_SetJobErrorHandler(
        ctx: *mut JSContext,
        cb: Option<unsafe extern "C" fn(*mut JSContext)>,
    );
    pub fn JS_DiscardPendingJobsForContext(target_ctx: *mut JSContext);
    pub fn JS_RecordHostErrorStack(val: JSValueConst);
    pub fn JS_GetSavedErrorStack(val: JSValueConst) -> JSValue;
    pub fn JS_NewRegExpScope(ctx: *mut JSContext) -> JSValue;
    pub fn JS_IsOneByteString(v: JSValueConst) -> bool;
    pub fn JS_NativesSyntaxEnabled(rt: *mut JSRuntime) -> bool;
    pub fn JS_AllowNativesSyntax(rt: *mut JSRuntime, enabled: bool);
    pub fn JS_WithSnapshotCodec(
        ctx: *mut JSContext,
        entry: JSValueConst,
        restore: bool,
        callback: JSValueConst,
    ) -> JSValue;
    pub fn JS_SetLoadingBuiltin(ctx: *mut JSContext, builtin: bool) -> bool;
    pub fn JS_SetCoverageHook(
        rt: *mut JSRuntime,
        hook: Option<
            unsafe extern "C" fn(
                *mut ::core::ffi::c_void,
                i32,
                *const ::core::ffi::c_void,
                *const ::core::ffi::c_char,
                usize,
                usize,
            ),
        >,
        opaque: *mut ::core::ffi::c_void,
    );
    pub fn JS_GetCoverageOpaque(rt: *mut JSRuntime) -> *mut ::core::ffi::c_void;
    pub fn JS_SetTraceLocations(ctx: *mut JSContext, trace: bool);
    pub fn JS_NewSharedArrayObject(
        ctx: *mut JSContext,
        id: u64,
        len: u32,
        owner: JSValueConst,
        access: JSValueConst,
    ) -> JSValue;
    pub fn JS_FindSharedArrayObject(ctx: *mut JSContext, id: u64) -> JSValue;
    pub fn JS_SharedArrayOwner(ctx: *mut JSContext, obj: JSValueConst) -> JSValue;
    pub fn JS_SetAsmWarningHandler(ctx: *mut JSContext, handler: JSValueConst);
    pub fn JS_MarkHostDataProperty(
        ctx: *mut JSContext,
        obj: JSValueConst,
        name: *const core::ffi::c_char,
    ) -> core::ffi::c_int;
    pub fn JS_SetDefaultPrepareStackTrace(ctx: *mut JSContext, handler: JSValueConst);
    pub fn JS_EnterHostFrame(ctx: *mut JSContext, frame: *mut JSHostFrame, file: *const c_char, name: *const c_char, line: c_int, column: c_int);
    pub fn JS_LeaveHostFrame(ctx: *mut JSContext, frame: *mut JSHostFrame);
    pub fn JS_SetTraceUncaught(ctx: *mut JSContext, trace: bool);
    pub fn JS_TakeThrowTrace(ctx: *mut JSContext) -> JSValue;
    pub fn JS_GetThrowSite(ctx: *mut JSContext, error: JSValue) -> JSValue;
    pub fn JS_GetCallSites(ctx: *mut JSContext, skip: JSValueConst, limit: u32) -> JSValue;
    pub fn JS_GetDetachedConstructorName(obj: JSValueConst) -> JSValue;
    pub fn JS_GetTypedArrayExtraKeys(
        ctx: *mut JSContext,
        obj: JSValueConst,
        hidden: bool,
    ) -> JSValue;
    pub fn JS_SetWorkerId(rt: *mut JSRuntime, id: u64);
    pub fn JS_SetVMInterruptHandler(rt: *mut JSRuntime, cb: JSInterruptHandler);
    pub fn JS_WakeWorker(id: u64);
    pub fn JS_NewDOMException(
        ctx: *mut JSContext,
        message: JSValueConst,
        name: JSValueConst,
    ) -> JSValue;
    pub fn JS_GetDOMExceptionInfo(
        val: JSValueConst,
        message: *mut JSValue,
        name: *mut JSValue,
    ) -> bool;
    pub fn JS_GetSharedArrayBufferOpaque(rt: *mut JSRuntime) -> *mut core::ffi::c_void;
    pub fn JS_AtomicsWaitAsync(
        ctx: *mut JSContext,
        argv: *mut JSValueConst,
        wake: unsafe extern "C" fn(*mut core::ffi::c_void),
        opaque: *mut core::ffi::c_void,
        ticket: *mut *mut core::ffi::c_void,
        duration_ns: *mut u64,
    ) -> JSValue;
    pub fn JS_FinishAtomicsWait(ctx: *mut JSContext, ticket: *mut core::ffi::c_void) -> bool;
    pub fn JS_ValueToModule(val: JSValueConst) -> *mut JSModuleDef;
    pub fn JS_ModuleToValue(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_GetModuleReqCount(m: *mut JSModuleDef) -> c_int;
    pub fn JS_GetModuleReqName(ctx: *mut JSContext, m: *mut JSModuleDef, idx: c_int) -> JSValue;
    pub fn JS_GetModuleReqAttributes(
        ctx: *mut JSContext,
        m: *mut JSModuleDef,
        idx: c_int,
    ) -> JSValue;
    pub fn JS_VmOwnSyntheticModule(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_SetModuleReqModule(
        ctx: *mut JSContext, m: *mut JSModuleDef, idx: c_int, dep: *mut JSModuleDef,
        owner: JSValueConst,
    ) -> c_int;
    pub fn JS_SetModuleResolved(m: *mut JSModuleDef, resolved: bool);
    pub fn JS_VmLinkModule(ctx: *mut JSContext, m: *mut JSModuleDef) -> c_int;
    pub fn JS_VmEvaluateModule(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_GetModuleStatus(m: *mut JSModuleDef) -> c_int;
    pub fn JS_GetModuleEvalException(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_ModuleHasTLA(m: *mut JSModuleDef) -> bool;
    pub fn JS_RequireModule(
        ctx: *mut JSContext,
        base: *const c_char,
        name: *const c_char,
        declared_meta: JSValueConst,
        interop: bool,
    ) -> JSValue;
    pub fn JS_GetBoxedPrimitive(val: JSValueConst) -> JSValue;
    pub fn JS_UncloneableName(val: JSValueConst) -> *const c_char;
    pub fn JS_IsNonDetachableArrayBuffer(obj: JSValueConst) -> c_int;
    pub fn JS_SetNonDetachableArrayBuffer(obj: JSValueConst, non_detachable: bool) -> c_int;
    pub fn JS_IsDetachedBufferSource(obj: JSValueConst) -> bool;
    pub fn JS_IsSharedArrayBuffer(obj: JSValueConst) -> bool;
    pub fn JS_GetBufferRange(obj: JSValueConst, data: *mut *mut u8, size: *mut usize) -> bool;
}

#[repr(C)]
pub struct JSHostFrame {
    prev: *mut JSHostFrame,
    boundary: *const c_void,
    file: *const c_char,
    name: *const c_char,
    line: c_int,
    column: c_int,
}
