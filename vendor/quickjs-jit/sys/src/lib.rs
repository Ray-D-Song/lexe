#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(clippy::unreadable_literal)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::upper_case_acronyms)]
#![allow(clippy::uninlined_format_args)]
#![no_std]

use ::core::ptr;

/// Common error message for converting between C `size_t` and Rust `usize`;
pub const SIZE_T_ERROR: &str =
    "conversion between C type 'size_t' and Rust type 'usize' overflowed.";

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

/// Build-time metadata generated from QuickJS's `quickjs-opcode.h` macros.
#[cfg(feature = "jit-abi")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JitGeneratedOpcode {
    pub opcode: u8,
    pub size: u8,
    pub n_pop: u8,
    pub n_push: u8,
    pub format: u8,
    pub format_name: &'static str,
    pub name: &'static str,
}

#[cfg(feature = "jit-abi")]
include!(concat!(env!("OUT_DIR"), "/quickjs-jit-opcodes.rs"));

/// Build-time metadata generated from the canonical helper X-macro table.
#[cfg(feature = "jit-abi")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JitGeneratedHelper {
    pub id: u16,
    pub name: &'static str,
    pub abi_types: &'static [u8],
    pub value_arity: u8,
    pub value_ownership: &'static [u8],
    pub output_ownership: u8,
    pub flags: u32,
}

#[cfg(feature = "jit-abi")]
include!(concat!(env!("OUT_DIR"), "/quickjs-jit-helpers.rs"));

#[doc(hidden)]
#[cfg(all(feature = "jit-test-support", feature = "bindgen"))]
pub const JIT_BINDGEN_BINDINGS: Option<&str> =
    Some(include_str!(concat!(env!("OUT_DIR"), "/bindings.rs")));

#[doc(hidden)]
#[cfg(all(feature = "jit-test-support", not(feature = "bindgen")))]
pub const JIT_BINDGEN_BINDINGS: Option<&str> = None;

#[cfg(not(feature = "bindgen"))]
include!(concat!("bindings/", bindings_env!("TARGET"), ".rs"));

// Lexe-specific QuickJS C extensions patched in build.rs
#[cfg(not(feature = "bindgen"))]
pub const JS_EVAL_FLAG_NO_RESOLVE: ::core::ffi::c_int = 1 << 8;
#[cfg(not(feature = "bindgen"))]
pub const JS_READ_OBJ_NO_RESOLVE: ::core::ffi::c_int = 1 << 4;
#[cfg(not(feature = "bindgen"))]
pub type JSGCHook = ::core::option::Option<
    unsafe extern "C" fn(
        rt: *mut JSRuntime,
        phase: ::core::ffi::c_int,
        flags: ::core::ffi::c_int,
        opaque: *mut ::core::ffi::c_void,
    ),
>;
#[cfg(not(feature = "bindgen"))]
pub type JSDynamicImportHook = ::core::option::Option<
    unsafe extern "C" fn(
        ctx: *mut JSContext,
        basename: JSValueConst,
        specifier: JSValueConst,
        attributes: JSValueConst,
        opaque: *mut ::core::ffi::c_void,
    ) -> JSValue,
>;
#[cfg(not(feature = "bindgen"))]
extern "C" {
    pub fn JS_IsNonDetachableArrayBuffer(obj: JSValueConst) -> ::core::ffi::c_int;
    pub fn JS_SetNonDetachableArrayBuffer(obj: JSValueConst, non_detachable: bool) -> ::core::ffi::c_int;
    pub fn JS_IsSharedArrayBuffer(obj: JSValueConst) -> bool;
    pub fn JS_SetGCHook(rt: *mut JSRuntime, gc_hook: JSGCHook, opaque: *mut ::core::ffi::c_void);
    pub fn JS_SetDynamicImportHook(
        rt: *mut JSRuntime,
        cb: JSDynamicImportHook,
        opaque: *mut ::core::ffi::c_void,
    );
    pub fn JS_SetCodegenFromStrings(ctx: *mut JSContext, allow: bool);
    pub fn JS_SetGlobalObject(ctx: *mut JSContext, global_obj: JSValue);
    pub fn JS_ExecutePendingJobForContext(
        rt: *mut JSRuntime,
        target_ctx: *mut JSContext,
    ) -> ::core::ffi::c_int;
    pub fn JS_ValueToModule(val: JSValueConst) -> *mut JSModuleDef;
    pub fn JS_ModuleToValue(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_GetModuleReqCount(m: *mut JSModuleDef) -> ::core::ffi::c_int;
    pub fn JS_GetModuleReqName(
        ctx: *mut JSContext,
        m: *mut JSModuleDef,
        idx: ::core::ffi::c_int,
    ) -> JSValue;
    pub fn JS_GetModuleReqAttributes(
        ctx: *mut JSContext,
        m: *mut JSModuleDef,
        idx: ::core::ffi::c_int,
    ) -> JSValue;
    pub fn JS_SetModuleReqModule(
        m: *mut JSModuleDef,
        idx: ::core::ffi::c_int,
        dep: *mut JSModuleDef,
    ) -> ::core::ffi::c_int;
    pub fn JS_SetModuleResolved(m: *mut JSModuleDef, resolved: bool);
    pub fn JS_GetModuleStatus(m: *mut JSModuleDef) -> ::core::ffi::c_int;
    pub fn JS_GetModuleEvalException(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
    pub fn JS_ModuleHasTLA(m: *mut JSModuleDef) -> bool;
    pub fn JS_VmLinkModule(ctx: *mut JSContext, m: *mut JSModuleDef) -> ::core::ffi::c_int;
    pub fn JS_VmEvaluateModule(ctx: *mut JSContext, m: *mut JSModuleDef) -> JSValue;
}

// Bindings generated for one target and used for another can silently get
// `size_t` wrong: Windows is LLP64, so a copy of the Linux file declares it as
// a 32-bit `c_ulong`, and every `size_t*` out-parameter overruns its slot.
const _: () = assert!(
    ::core::mem::size_of::<size_t>() == ::core::mem::size_of::<usize>(),
    "the bindings declare `size_t` with the wrong width for this target"
);

#[cfg(target_pointer_width = "64")]
include!("inlines/ptr_64.rs");

#[cfg(target_pointer_width = "32")]
include!("inlines/ptr_32_nan_boxing.rs");

include!("inlines/common.rs");
