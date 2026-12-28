// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! On-disk QuickJS bytecode compile cache backing `node:module`
//! `enableCompileCache`, `flushCompileCache`, `getCompileCacheDir`,
//! `NODE_COMPILE_CACHE`, and `NODE_DISABLE_COMPILE_CACHE`.

use std::{
    collections::HashMap,
    env,
    ffi::{c_void, CString},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use rquickjs::{
    function::{Constructor, Opt},
    qjs, Ctx, Error, Function, Module, Object, Result, Value, WriteOptions,
};

const MAGIC: &[u8; 4] = b"LXCC";
// Bytecode opcodes and first-line CJS location metadata changed together.
const CACHE_VERSION: u32 = 4;
pub(super) const CJS_PREFIX: &str =
    "(function (exports, require, module, __filename, __dirname) { ";
const KIND_CJS: u8 = 1;
const KIND_ESM: u8 = 2;
const KIND_STRIP: u8 = 6;
const KIND_TRANSFORM: u8 = 7;
const KIND_TRANSFORM_MAP: u8 = 8;

pub const STATUS_FAILED: i32 = 0;
pub const STATUS_ENABLED: i32 = 1;
pub const STATUS_ALREADY_ENABLED: i32 = 2;
pub const STATUS_DISABLED: i32 = 3;

fn cache_debug_enabled() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| {
        env::var("NODE_DEBUG_NATIVE").is_ok_and(|flags| {
            flags
                .split([',', ' '])
                .any(|item| item == "*" || item.eq_ignore_ascii_case("compile_cache"))
        })
    })
}
macro_rules! cache_debug {
    ($($arg:tt)*)=> {
        if cache_debug_enabled() { eprintln!("[compile_cache] {}",format_args!($($arg)*)); }
    };
}

fn cache_type(kind: u8) -> &'static str {
    match kind {
        KIND_CJS => "CommonJS",
        KIND_ESM => "ESM",
        KIND_STRIP => "StrippedTypeScript",
        KIND_TRANSFORM => "TransformedTypeScript",
        KIND_TRANSFORM_MAP => "TransformedTypeScriptWithSourceMaps",
        _ => "Unknown",
    }
}

struct Pending {
    kind: u8,
    name: String,
    blob: Arc<[u8]>,
}

#[derive(Default)]
struct CacheRuntime {
    disabled_by_env: bool,
    base_dir: Option<PathBuf>,
    versioned_dir: Option<PathBuf>,
    dirty: HashMap<String, Pending>,
    memory: HashMap<String, Arc<[u8]>>,
}

static COMPILE_CACHE: OnceLock<Mutex<CacheRuntime>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<CacheRuntime> {
    COMPILE_CACHE.get_or_init(|| {
        let disabled = is_disabled_by_env();
        let mut rt = CacheRuntime {
            disabled_by_env: disabled,
            ..Default::default()
        };
        if disabled {
            cache_debug!("Disabled by NODE_DISABLE_COMPILE_CACHE");
        } else {
            if let Ok(dir) = env::var("NODE_COMPILE_CACHE") {
                if !dir.is_empty() {
                    let _ = enable_in_runtime(&mut rt, Some(dir));
                }
            }
        }
        Mutex::new(rt)
    })
}

fn is_disabled_by_env() -> bool {
    env::var("NODE_DISABLE_COMPILE_CACHE")
        .map(|v| !v.is_empty())
        .unwrap_or(false)
}

fn runtime_tag() -> String {
    format!(
        "lexe-{}-{}-{}",
        env!("CARGO_PKG_VERSION"),
        env::consts::ARCH,
        env::consts::OS
    )
}

fn enable_in_runtime(
    rt: &mut CacheRuntime,
    requested_dir: Option<String>,
) -> std::result::Result<(i32, Option<String>, Option<String>), String> {
    if rt.disabled_by_env || is_disabled_by_env() {
        rt.disabled_by_env = true;
        return Ok((
            STATUS_DISABLED,
            None,
            Some("Disabled by NODE_DISABLE_COMPILE_CACHE".to_string()),
        ));
    }

    if let Some(ref versioned) = rt.versioned_dir {
        return Ok((
            STATUS_ALREADY_ENABLED,
            Some(versioned.to_string_lossy().into_owned()),
            None,
        ));
    }

    let base_str = match requested_dir {
        Some(d) => {
            if d.is_empty() {
                return Err("Cache directory path must not be empty".to_string());
            }
            d
        },
        None => match env::var("NODE_COMPILE_CACHE") {
            Ok(d) if !d.is_empty() => d,
            _ => env::temp_dir()
                .join("node-compile-cache")
                .to_string_lossy()
                .into_owned(),
        },
    };

    let base_path = PathBuf::from(&base_str);
    let resolved_base = if base_path.is_absolute() {
        base_path
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(base_path)
    };
    let versioned_path = resolved_base.join(runtime_tag());

    // Both environment and API activation must respect the same permission
    // model before creating any directory or reading persisted bytecode.
    for (permission, scope) in [("write", "fs.write"), ("read", "fs.read")] {
        let dir = versioned_path.to_string_lossy();
        if !lexe_utils::permissions::has(scope, Some(&dir)) {
            let reason = format!(
                "Skipping compile cache because {permission} permission for {dir} is not granted"
            );
            cache_debug!("{reason}");
            return Err(reason);
        }
    }
    fs::create_dir_all(&versioned_path)
        .map_err(|e| format!("Failed to enable compile cache: {e}"))?;

    let base_out = resolved_base.to_string_lossy().into_owned();
    rt.base_dir = Some(resolved_base);
    rt.versioned_dir = Some(versioned_path);
    Ok((STATUS_ENABLED, Some(base_out), None))
}

fn throw_type_code(ctx: &Ctx<'_>, code: &str, message: &str) -> Error {
    if let Ok(ctor) = ctx.globals().get::<_, Constructor>("TypeError") {
        if let Ok(err) = ctor.construct::<_, Object>((message,)) {
            let _ = err.set("code", code);
            return ctx.throw(err.into_value());
        }
    }
    rquickjs::Exception::throw_type(ctx, message)
}

/// JS `module.enableCompileCache([cacheDir])`.
pub fn enable_compile_cache<'js>(ctx: Ctx<'js>, cache_dir: Opt<Value<'js>>) -> Result<Object<'js>> {
    let dir_arg = match cache_dir.0 {
        None => None,
        Some(v) if v.is_undefined() => None,
        Some(v) => Some(
            v.as_string()
                .ok_or_else(|| {
                    throw_type_code(&ctx, "ERR_INVALID_ARG_TYPE", "cacheDir should be a string")
                })?
                .to_string()?,
        ),
    };

    let outcome = {
        let mut rt = cache_lock().lock().unwrap();
        enable_in_runtime(&mut rt, dir_arg)
    };

    let res = Object::new(ctx)?;
    match outcome {
        Ok((status, directory, message)) => {
            res.set("status", status)?;
            if let Some(dir) = directory {
                res.set("directory", dir)?;
            }
            if let Some(msg) = message {
                res.set("message", msg)?;
            }
        },
        Err(msg) => {
            res.set("status", STATUS_FAILED)?;
            res.set("message", msg)?;
        },
    }
    Ok(res)
}

/// JS `module.flushCompileCache([keepDeserializedCache])`.
pub fn flush_compile_cache(ctx: Ctx<'_>, keep: Opt<Value<'_>>) -> Result<()> {
    let keep_mem = match keep.0 {
        None => false,
        Some(v) if v.is_undefined() => false,
        Some(v) => match v.as_bool() {
            Some(b) => b,
            None => {
                return Err(throw_type_code(
                    &ctx,
                    "ERR_INVALID_ARG_TYPE",
                    "keepDeserializedCache should be a boolean",
                ));
            },
        },
    };

    flush_dirty_to_disk(keep_mem);
    cache_debug!("module.flushCompileCache() finished");
    Ok(())
}

/// JS `module.getCompileCacheDir()`.
pub fn get_compile_cache_dir(ctx: Ctx<'_>) -> Value<'_> {
    let rt = cache_lock().lock().unwrap();
    if rt.disabled_by_env {
        return Value::new_undefined(ctx);
    }
    match rt.versioned_dir {
        Some(ref dir) => rquickjs::String::from_str(ctx.clone(), &dir.to_string_lossy())
            .map(|s| s.into_value())
            .unwrap_or_else(|_| Value::new_undefined(ctx)),
        None => Value::new_undefined(ctx),
    }
}

pub fn flush_dirty_to_disk(keep_memory_cache: bool) {
    let (dir_opt, dirty_items) = {
        let mut rt = cache_lock().lock().unwrap();
        let dirty = std::mem::take(&mut rt.dirty);
        if !keep_memory_cache {
            rt.memory.clear();
        }
        (rt.versioned_dir.clone(), dirty)
    };

    let Some(dir) = dir_opt else {
        return;
    };
    if dirty_items.is_empty() {
        return;
    }
    let _ = fs::create_dir_all(&dir);
    for (key, Pending { kind, name, blob }) in dirty_items {
        use std::io::Write;
        let final_path = dir.join(format!("{key}.lxb"));
        let tmp_path = dir.join(format!("{key}.{}.tmp", std::process::id()));
        let result = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .and_then(|mut file| {
                let write = file.write_all(&blob);
                drop(file);
                let result = write.and_then(|()| fs::rename(&tmp_path, &final_path));
                if result.is_err() {
                    let _ = fs::remove_file(&tmp_path);
                }
                result
            });
        cache_debug!(
            "writing cache for {} {} to {}...{}",
            cache_type(kind),
            name,
            final_path.display(),
            result.map_or_else(|err| err.to_string(), |()| "success".into())
        );
    }
}

pub fn is_enabled() -> bool {
    let rt = cache_lock().lock().unwrap();
    !rt.disabled_by_env && rt.versioned_dir.is_some()
}

/// Touch cache lock during module subsystem init so `NODE_COMPILE_CACHE` activates eagerly.
pub fn init_from_env() {
    let _ = cache_lock();
}

fn encode_entry(kind: u8, digest: &[u8; 32], code_len: usize, bytecode: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 4 + 1 + 32 + 8 + bytecode.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&CACHE_VERSION.to_le_bytes());
    out.push(kind);
    out.extend_from_slice(digest);
    out.extend_from_slice(&(code_len as u64).to_le_bytes());
    out.extend_from_slice(bytecode);
    out
}

fn decode_entry<'a>(
    blob: &'a [u8],
    expected_kind: u8,
    expected_digest: &[u8; 32],
    expected_len: usize,
) -> Option<&'a [u8]> {
    if blob.len() < 49 {
        return None;
    }
    if &blob[0..4] != MAGIC {
        return None;
    }
    let ver = u32::from_le_bytes(blob[4..8].try_into().ok()?);
    if ver != CACHE_VERSION || blob[8] != expected_kind {
        return None;
    }
    if &blob[9..41] != expected_digest {
        return None;
    }
    let stored_len = u64::from_le_bytes(blob[41..49].try_into().ok()?) as usize;
    if stored_len != expected_len {
        return None;
    }
    Some(&blob[49..])
}

fn cache_key_and_digest(kind: u8, filename: &str, source_bytes: &[u8]) -> (String, [u8; 32]) {
    let mut hasher = Sha256::new();
    hasher.update(&[kind]);
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update(b"\0");
    hasher.update(filename.as_bytes());
    hasher.update(b"\0");
    // Each file and format has one on-disk slot. Validate the contents
    // independently, so edits replace the old entry instead of leaving an
    // unbounded series of duplicate blobs in the cache.
    let key = to_hex(&hasher.clone().finalize());
    #[cfg(feature = "process")]
    if matches!(kind, KIND_CJS | KIND_ESM) && lexe_process::has_exec_flag("--trace-env-js-stack") {
        hasher.update(b"detailed-locations\0");
    }
    #[cfg(feature = "process")]
    if matches!(kind, KIND_CJS | KIND_ESM)
        && lexe_process::has_exec_flag("--experimental-transform-types")
        && matches!(
            std::path::Path::new(filename)
                .extension()
                .and_then(|s| s.to_str()),
            Some("ts" | "cts" | "mts")
        )
    {
        hasher.update(&[lexe_process::source_maps_default() as u8]);
    }
    hasher.update(&(source_bytes.len() as u64).to_le_bytes());
    hasher.update(source_bytes);
    let digest = hasher.finalize();
    (key, digest)
}

fn read_cached_blob(
    key: &str,
    kind: u8,
    name: &str,
    digest: &[u8; 32],
    len: usize,
) -> Option<Arc<[u8]>> {
    let dir_opt = {
        let rt = cache_lock().lock().unwrap();
        if let Some(mem) = rt.memory.get(key) {
            return Some(mem.clone());
        }
        if let Some(dirty) = rt.dirty.get(key) {
            return Some(dirty.blob.clone());
        }
        rt.versioned_dir.clone()
    };
    let dir = dir_opt?;
    let path = dir.join(format!("{key}.lxb"));
    let data = fs::read(&path);
    let status = match &data {
        Ok(blob) if decode_entry(blob, kind, digest, len).is_some() => "success",
        Ok(blob) if blob.len() >= 49 && &blob[..4] == MAGIC && &blob[9..41] != digest => {
            cache_debug!(
                "reading cache from {} for {} {}...code hash mismatch: expected {}, found {}",
                path.display(),
                cache_type(kind),
                name,
                to_hex(digest),
                to_hex(blob[9..41].try_into().unwrap())
            );
            return None;
        },
        Ok(_) => "invalid cache header or size mismatch",
        Err(_) => "miss",
    };
    cache_debug!(
        "reading cache from {} for {} {}...{}",
        path.display(),
        cache_type(kind),
        name,
        status
    );
    if status != "success" {
        return None;
    }
    Some(data.ok()?.into())
}

fn accept_blob(key: &str, kind: u8, name: &str, blob: Arc<[u8]>) {
    if matches!(kind, KIND_CJS | KIND_ESM) {
        cache_debug!("QuickJS equivalent of V8 code cache for {} {} was accepted, keeping the in-memory entry",cache_type(kind),name);
    }
    let mut rt = cache_lock().lock().unwrap();
    rt.memory.insert(key.to_owned(), blob);
    if !rt.dirty.contains_key(key) {
        cache_debug!(
            "skip persisting {} {} because cache was the same",
            cache_type(kind),
            name
        );
    }
}

fn store_cached_blob(key: String, blob: Vec<u8>, kind: u8, name: &str) {
    let mut rt = cache_lock().lock().unwrap();
    if rt.disabled_by_env || rt.versioned_dir.is_none() {
        return;
    }
    cache_debug!(
        "{} {} was not initialized, initializing the in-memory entry",
        cache_type(kind),
        name
    );
    let blob: Arc<[u8]> = blob.into();
    rt.memory.insert(key.clone(), blob.clone());
    rt.dirty.insert(
        key,
        Pending {
            kind,
            name: name.to_owned(),
            blob,
        },
    );
}

#[cfg(feature = "process")]
pub(super) enum TransformMode {
    Strip,
    Transform,
    SourceMap,
}

/// Transpilation and bytecode caches have different inputs. A warm load
/// must restore the source map even if the compiled code is already cached.
#[cfg(feature = "process")]
pub(super) fn transform_cached<E>(
    name: &str,
    source: &str,
    mode: TransformMode,
    compile: impl FnOnce() -> std::result::Result<(String, String), E>,
) -> std::result::Result<(String, String), E> {
    if !is_enabled() {
        return compile();
    }
    let kind = match mode {
        TransformMode::Strip => KIND_STRIP,
        TransformMode::Transform => KIND_TRANSFORM,
        TransformMode::SourceMap => KIND_TRANSFORM_MAP,
    };
    let (key, digest) = cache_key_and_digest(kind, name, source.as_bytes());
    if let Some(blob) = read_cached_blob(&key, kind, name, &digest, source.len()) {
        if let Some(result) =
            decode_entry(&blob, kind, &digest, source.len()).and_then(decode_transformation)
        {
            cache_debug!(
                "retrieving transpile cache for {} {}...success",
                cache_type(kind),
                name
            );
            accept_blob(&key, kind, name, blob);
            return Ok(result);
        }
    }
    cache_debug!("no transpile cache for {} {}", cache_type(kind), name);
    let (code, map) = compile()?;
    let mut body = Vec::with_capacity(8 + map.len() + code.len());
    body.extend_from_slice(&(map.len() as u64).to_le_bytes());
    body.extend_from_slice(map.as_bytes());
    body.extend_from_slice(code.as_bytes());
    cache_debug!(
        "saving transpilation cache for {} {}",
        cache_type(kind),
        name
    );
    store_cached_blob(
        key,
        encode_entry(kind, &digest, source.len(), &body),
        kind,
        name,
    );
    Ok((code, map))
}

#[cfg(feature = "process")]
fn decode_transformation(bytes: &[u8]) -> Option<(String, String)> {
    let size = usize::try_from(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?)).ok()?;
    let (map, code) = bytes[8..].split_at_checked(size)?;
    Some((
        std::str::from_utf8(code).ok()?.to_string(),
        std::str::from_utf8(map).ok()?.to_string(),
    ))
}

fn eval_global_function_from_bytecode<'js>(ctx: &Ctx<'js>, bc: &[u8]) -> Option<Function<'js>> {
    let ctx_raw = ctx.as_raw().as_ptr();
    let obj = unsafe {
        qjs::JS_ReadObject(
            ctx_raw,
            bc.as_ptr(),
            bc.len() as qjs::size_t,
            qjs::JS_READ_OBJ_BYTECODE as std::ffi::c_int,
        )
    };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(obj) == qjs::JS_TAG_EXCEPTION } {
        unsafe {
            qjs::JS_FreeValue(ctx_raw, obj);
            let exc = qjs::JS_GetException(ctx_raw);
            qjs::JS_FreeValue(ctx_raw, exc);
        }
        return None;
    }
    let fn_val = unsafe { qjs::JS_EvalFunction(ctx_raw, obj) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(fn_val) == qjs::JS_TAG_EXCEPTION } {
        unsafe {
            qjs::JS_FreeValue(ctx_raw, fn_val);
            let exc = qjs::JS_GetException(ctx_raw);
            qjs::JS_FreeValue(ctx_raw, exc);
        }
        return None;
    }
    let val = unsafe { Value::from_raw(ctx.clone(), fn_val) };
    val.into_function()
}

/// Compile or load cached QuickJS bytecode for a CommonJS module wrapper function.
pub fn compile_cjs_with_cache<'js>(
    ctx: &Ctx<'js>,
    wrapped_code: &str,
    filename: &str,
) -> Result<Function<'js>> {
    // Coverage requires original input positions and a registration for
    // every function, neither of which is in serialized bytecode.
    let enabled = is_enabled() && !lexe_utils::coverage::active(ctx);
    let (key, digest) = if enabled {
        cache_key_and_digest(KIND_CJS, filename, wrapped_code.as_bytes())
    } else {
        (String::new(), [0u8; 32])
    };

    if enabled {
        if let Some(blob) = read_cached_blob(&key, KIND_CJS, filename, &digest, wrapped_code.len())
        {
            if let Some(bc) = decode_entry(&blob, KIND_CJS, &digest, wrapped_code.len()) {
                if let Some(func) = eval_global_function_from_bytecode(ctx, bc) {
                    accept_blob(&key, KIND_CJS, filename, blob);
                    return Ok(func);
                }
            }
        }
    }

    let c_code = CString::new(wrapped_code).map_err(|_| {
        rquickjs::Exception::throw_syntax(ctx, "NUL byte in CommonJS module source")
    })?;
    let c_file = CString::new(filename).map_err(|_| {
        rquickjs::Exception::throw_syntax(ctx, "NUL byte in CommonJS module filename")
    })?;
    let ctx_raw = ctx.as_raw().as_ptr();
    // The stock Module.wrap prefix is not part of the source file. Keep
    // custom wrappers untouched, including wrappers with extra lines.
    let prefix = if wrapped_code.starts_with(CJS_PREFIX) {
        CJS_PREFIX.len()
    } else {
        0
    };
    let compiled = unsafe {
        let _event =
            lexe_utils::trace_events::script("V8.ScriptCompiler", filename, wrapped_code.len());
        qjs::JS_CompilePrefixedScript(
            ctx_raw,
            c_code.as_ptr(),
            wrapped_code.len() as qjs::size_t,
            c_file.as_ptr(),
            prefix as qjs::size_t,
        )
    };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(compiled) == qjs::JS_TAG_EXCEPTION } {
        if enabled {
            cache_debug!(
                "skip persisting CommonJS {} because the cache was not initialized",
                filename
            );
        }
        unsafe { qjs::JS_FreeValue(ctx_raw, compiled) };
        return Err(Error::Exception);
    }

    if enabled {
        let mut size: qjs::size_t = 0;
        let ptr = unsafe {
            qjs::JS_WriteObject(
                ctx_raw,
                &mut size,
                compiled,
                qjs::JS_WRITE_OBJ_BYTECODE as std::ffi::c_int,
            )
        };
        if !ptr.is_null() {
            let bc = unsafe { std::slice::from_raw_parts(ptr, size as usize) };
            let blob = encode_entry(KIND_CJS, &digest, wrapped_code.len(), bc);
            unsafe { qjs::js_free(ctx_raw, ptr as *mut c_void) };
            store_cached_blob(key, blob, KIND_CJS, filename);
        }
    }

    let fn_val = unsafe { qjs::JS_EvalFunction(ctx_raw, compiled) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(fn_val) == qjs::JS_TAG_EXCEPTION } {
        unsafe { qjs::JS_FreeValue(ctx_raw, fn_val) };
        return Err(Error::Exception);
    }
    let val = unsafe { Value::from_raw(ctx.clone(), fn_val) };
    val.into_function()
        .ok_or_else(|| rquickjs::Exception::throw_type(ctx, "Compiled CJS wrapper is not callable"))
}

/// Enable Node's unbound CommonJS-name diagnostics only for user ESM. The
/// engine consumes the scope before resolving any nested modules. Generated
/// bridge modules and internal scripts can still use the host bindings.
pub fn declare_user_esm<'js>(ctx: &Ctx<'js>, name: &str, source: &[u8]) -> Result<Module<'js>> {
    use crate::package::resolver::{read_package_scope_type, PackageScopeType};
    let file = super::resolver::file_url_to_path_and_query(name);
    let path = file.as_ref().map(|(path, _)| path.as_str()).unwrap_or(name);
    let hint = path.ends_with(".js")
        && !path.starts_with("data:")
        && matches!(read_package_scope_type(path), Ok(PackageScopeType::Module));
    let raw = ctx.as_raw().as_ptr();
    unsafe {
        qjs::JS_SetNextModuleScope(raw, if hint { 2 } else { 1 });
        // The display URL must not change resolution or the module cache key.
        if std::path::Path::new(name).is_absolute() {
            let url = super::resolver::path_or_url_to_file_url(name);
            if qjs::JS_SetNextModuleURL(raw, url.as_ptr().cast(), url.len() as qjs::size_t) < 0 {
                qjs::JS_SetNextModuleScope(raw, 0);
                return Err(rquickjs::Error::Exception);
            }
        }
    }
    let _event = lexe_utils::trace_events::script("V8.ScriptCompiler", name, source.len());
    let module = Module::declare(ctx.clone(), name, source);
    // Also reset the one-shot flag if filename/source conversion failed.
    unsafe {
        qjs::JS_SetNextModuleScope(raw, 0);
    }
    if super::ts_strip::is_typescript_filename(path)
        && module.as_ref().is_err_and(|e| e.is_exception())
    {
        let thrown = ctx.catch();
        if let Some(error) = thrown.as_exception() {
            if error
                .get::<_, String>("name")
                .is_ok_and(|n| n == "SyntaxError")
                && !error.contains_key("code")?
            {
                lexe_utils::error::set_code(error.as_object(), "ERR_INVALID_TYPESCRIPT_SYNTAX")?;
            }
        }
        return Err(ctx.throw(thrown));
    }
    module
}

/// Declare an ESM `Module` using the on-disk compile cache when enabled.
pub fn declare_esm_with_cache<'js>(
    ctx: &Ctx<'js>,
    module_name: &str,
    source: &[u8],
) -> Result<Module<'js>> {
    if let Ok(source) = std::str::from_utf8(source) {
        super::facade::register_source_map(ctx, module_name, source, None)?;
    }
    // Coverage requires original input positions and a registration for
    // every function, neither of which is in serialized bytecode.
    let enabled = is_enabled() && !lexe_utils::coverage::active(ctx);
    let (key, digest) = if enabled {
        cache_key_and_digest(KIND_ESM, module_name, source)
    } else {
        (String::new(), [0u8; 32])
    };

    if enabled {
        if let Some(blob) = read_cached_blob(&key, KIND_ESM, module_name, &digest, source.len()) {
            if let Some(bc) = decode_entry(&blob, KIND_ESM, &digest, source.len()) {
                if let Ok(module) = unsafe { Module::load(ctx.clone(), bc) } {
                    accept_blob(&key, KIND_ESM, module_name, blob);
                    return Ok(module);
                }
            }
        }
    }

    let module = declare_user_esm(ctx, module_name, source).inspect_err(|_| {
        if enabled {
            cache_debug!(
                "skip persisting ESM {} because the cache was not initialized",
                module_name
            );
        }
    })?;
    if enabled {
        if let Ok(bc) = module.write(WriteOptions::default()) {
            let blob = encode_entry(KIND_ESM, &digest, source.len(), &bc);
            store_cached_blob(key, blob, KIND_ESM, module_name);
        }
    }
    Ok(module)
}

fn to_hex(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/// Minimal FIPS 180-4 SHA-256 so `lexe_modules` does not depend on optional `lexe_crypto`.
#[derive(Clone)]
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        while !data.is_empty() {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&self.total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, w) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_empty_vector() {
        let h = Sha256::new().finalize();
        assert_eq!(
            to_hex(&h),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn roundtrips_entry_encoding() {
        let (_, dig) = cache_key_and_digest(KIND_CJS, "a.js", b"code");
        let blob = encode_entry(KIND_CJS, &dig, 4, b"bc123");
        assert_eq!(decode_entry(&blob, KIND_CJS, &dig, 4), Some(&b"bc123"[..]));
        assert_eq!(decode_entry(&blob, KIND_ESM, &dig, 4), None);
        assert_eq!(decode_entry(&blob, KIND_CJS, &dig, 5), None);
    }
}
