// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::io;
use std::path::PathBuf;

use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_encoding::NodeEncoding;
use lexe_url::{file_path_from_url, url_class::URL};
use lexe_utils::{bytes::ObjectBytes, object::ObjectExt};
use rquickjs::{
    function::{Opt, Rest},
    Class, Ctx, Exception, IntoJs, Result, Value,
};

use crate::errors::{create_fs_error, FsCallback};

const SYSCALL: &str = "realpath";

/// Convert raw OS names only at the JS boundary, after validation.
#[derive(Clone, Default)]
pub(crate) struct RealpathOptions(Option<String>);

impl RealpathOptions {
    pub(crate) fn is_buffer(&self) -> bool {
        self.0.as_deref() == Some("buffer")
    }

    pub(crate) fn new(ctx: &Ctx<'_>, label: Option<String>) -> Result<Self> {
        if let Some(enc) = &label {
            if !enc.is_empty() && enc != "buffer" && NodeEncoding::parse(enc).is_none() {
                return Err(crate::validate::invalid_encoding(ctx, enc));
            }
        }
        Ok(Self(label))
    }

    pub(crate) fn encode<'js>(&self, ctx: &Ctx<'js>, bytes: Vec<u8>) -> Result<Value<'js>> {
        match self.0.as_deref() {
            None | Some("") => String::from_utf8_lossy(&bytes).into_owned().into_js(ctx),
            Some("buffer") => Buffer(bytes).into_js(ctx),
            Some(label) => Buffer(bytes).to_string(ctx, label)?.into_js(ctx),
        }
    }

    pub(crate) fn encode_path<'js>(&self, ctx: &Ctx<'js>, path: PathBuf) -> Result<Value<'js>> {
        #[cfg(unix)]
        let bytes = std::os::unix::ffi::OsStringExt::into_vec(path.into_os_string());
        #[cfg(not(unix))]
        let bytes = path.to_string_lossy().into_owned().into_bytes();
        self.encode(ctx, bytes)
    }
}

pub(crate) fn parse_options<'js>(
    ctx: &Ctx<'js>,
    value: Option<Value<'js>>,
) -> Result<RealpathOptions> {
    let label = match value {
        None => None,
        Some(v) if v.is_null() || v.is_undefined() => None,
        Some(value) => {
            if let Some(encoding) = value.as_string() {
                Some(encoding.to_string()?)
            } else if let Some(obj) = value.as_object() {
                obj.get_optional::<_, String>("encoding")?
            } else {
                return Err(lexe_utils::error::invalid_arg(
                    ctx,
                    "options",
                    "string or Object",
                    Some(&value),
                ));
            }
        },
    };
    RealpathOptions::new(ctx, label)
}

/// Coerce a path-like value to a filesystem string (Node-style broad accept list).
///
/// Used by `realpath` / `realpathSync`. Accepts:
/// - `string`
/// - any `ArrayBuffer` / TypedArray / DataView byte view via [`ObjectBytes`]
///   with **strict** UTF-8 (invalid sequences throw; no U+FFFD replacement)
/// - `URL` with `file:` protocol via [`file_path_from_url`]
///
/// For `createReadStream`, use [`validated_path`] which
/// additionally rejects non-Uint8Array views (Node CRS parity).
pub(crate) fn path_from_value<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
    if let Ok(url) = Class::<URL>::from_value(&value) {
        return without_nul(ctx, file_path_from_url(ctx, &url.borrow().inner())?);
    }

    if let Some(obj) = value.as_object() {
        if let Some(bytes) = ObjectBytes::from_array_buffer(obj)? {
            // Lexe also accepts other views in realpath. Preserve their
            // filesystem errors, including invalid paths with embedded NUL.
            let node_path = matches!(bytes, ObjectBytes::U8Array(_));
            let path = String::from_utf8(bytes.as_bytes(ctx)?.to_vec()).map_err(|_| {
                Exception::throw_type(
                    ctx,
                    "The argument 'path' must be a string, Uint8Array, or URL without invalid UTF-8",
                )
            })?;
            return if node_path {
                without_nul(ctx, path)
            } else {
                Ok(path)
            };
        }
    }

    if let Some(string) = value.as_string() {
        return without_nul(ctx, string.to_string()?);
    }

    Err(Exception::throw_type(
        ctx,
        "The \"path\" argument must be of type string or an instance of Buffer or URL",
    ))
}

pub(crate) fn os_path<'js>(ctx: &Ctx<'js>, val: Value<'js>, arg_name: &str) -> Result<PathBuf> {
    // Preserve opaque Unix byte paths, but never coerce arbitrary views
    // or an object's href property into the name of a file to replace.
    #[cfg(unix)]
    if let Some(obj) = val.as_object() {
        if let Some(ObjectBytes::U8Array(view)) = ObjectBytes::from_array_buffer_view(obj)? {
            use std::os::unix::ffi::OsStrExt;
            let bytes = view.as_bytes().ok_or_else(|| {
                crate::fd_sync::throw_invalid_arg_value(ctx, "Buffer is detached")
            })?;
            if bytes.contains(&0) {
                return Err(crate::fd_sync::throw_invalid_arg_value(
                    ctx,
                    "Path must not contain null bytes",
                ));
            }
            return Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
        }
    }
    named_path(ctx, val, arg_name).map(PathBuf::from)
}

pub(crate) fn file_path<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<PathBuf> {
    os_path(ctx, value, "path")
}

// Never authorize an opaque byte path against a different name containing
// replacement characters. An unrestricted grant still covers all byte paths.
pub(crate) fn authorize(ctx: &Ctx<'_>, path: &std::path::Path, write: bool) -> Result<()> {
    use lexe_utils::permissions::{deny_error, has, is_enabled};
    if !is_enabled() {
        return Ok(());
    }
    let (scope, name) = if write {
        ("fs.write", "FileSystemWrite")
    } else {
        ("fs.read", "FileSystemRead")
    };
    if !has(scope, path.to_str()) {
        return Err(deny_error(ctx, name, path.to_str()));
    }
    Ok(())
}

/// Mutating entry points only accept strings, file URLs and Uint8Array paths.
pub(crate) fn validated_path<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String> {
    named_path(ctx, value, "path")
}

pub(crate) fn named_path<'js>(ctx: &Ctx<'js>, value: Value<'js>, name: &str) -> Result<String> {
    without_nul(ctx, strict_path(ctx, value, name)?)
}

fn without_nul(ctx: &Ctx<'_>, path: String) -> Result<String> {
    if path.as_bytes().contains(&0) {
        return Err(crate::fd_sync::throw_invalid_arg_value(
            ctx,
            "The argument 'path' must be a string, Uint8Array, or URL without null bytes",
        ));
    }
    Ok(path)
}

fn strict_path<'js>(ctx: &Ctx<'js>, value: Value<'js>, name: &str) -> Result<String> {
    if let Ok(url) = Class::<URL>::from_value(&value) {
        return file_path_from_url(ctx, &url.borrow().inner());
    }

    if let Some(obj) = value.as_object() {
        if let Some(ObjectBytes::U8Array(bytes)) = ObjectBytes::from_array_buffer_view(obj)? {
            let raw = bytes
                .as_bytes()
                .ok_or_else(|| Exception::throw_type(ctx, "ArrayBuffer is detached"))?;
            return String::from_utf8(raw.to_vec()).map_err(|_| crate::fd_sync::throw_invalid_arg_value(
                ctx, "The argument 'path' must be a string, Uint8Array, or URL without invalid UTF-8"));
        }
    }
    if let Some(string) = value.as_string() {
        return string.to_string();
    }
    Err(lexe_utils::error::invalid_arg(
        ctx,
        name,
        "string or an instance of Buffer or URL",
        Some(&value),
    ))
}

/// Strip Windows extended-length / UNC prefixes to match Node-style paths.
fn normalize_canonical_path(path: PathBuf) -> String {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
        s.into_owned()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

pub(crate) fn encode_realpath_result<'js>(
    ctx: &Ctx<'js>,
    path: String,
    options: &RealpathOptions,
) -> Result<Value<'js>> {
    options.encode(ctx, path.into_bytes())
}

// Linux procfs exposes pipe and socket descriptors as magic symlinks.
// The target is a label, not an actual path for canonicalize(3) to follow.
// JS realpath resolves that final link once. The native variant propagates
// the OS error unchanged.
fn finish_canonicalize<const NATIVE: bool>(
    _path: &str,
    result: io::Result<PathBuf>,
) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    if !NATIVE
        && result
            .as_ref()
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
    {
        use std::{fs, os::unix::fs::FileTypeExt, path::Path};
        if fs::metadata(_path).is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket()) {
            let mut link = PathBuf::from(_path);
            for _ in 0..40 {
                let parent = fs::canonicalize(
                    link.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or(Path::new(".")),
                )?;
                let target = fs::read_link(&link)?;
                link = parent.join(&target);
                if target
                    .to_str()
                    .is_some_and(|s| s.starts_with("pipe:[") || s.starts_with("socket:["))
                {
                    return Ok(normalize_canonical_path(link));
                }
            }
        }
    }
    result.map(normalize_canonical_path)
}

struct ResolutionError {
    error: io::Error,
    syscall: &'static str,
    path: String,
}

fn prepare_path<const NATIVE: bool>(path: String) -> Result<String> {
    if NATIVE {
        Ok(path)
    } else {
        lexe_path::resolve_path([path])
    }
}

// Keep a single canonicalization on the successful hot path. If it fails,
// JS realpath reports the first missing component (lstat) or broken link
// (stat). Native realpath and fs/promises report the original OS operation.
fn resolve<const NATIVE: bool>(path: String) -> std::result::Result<String, ResolutionError> {
    finish_canonicalize::<NATIVE>(&path, std::fs::canonicalize(&path)).map_err(|error| {
        if !NATIVE && !lexe_utils::permissions::is_enabled() {
            let mut prefix = PathBuf::new();
            for part in std::path::Path::new(&path).components() {
                prefix.push(part);
                let failure = match std::fs::symlink_metadata(&prefix) {
                    Err(e) => Some(("lstat", e)),
                    Ok(meta) if meta.is_symlink() => {
                        std::fs::metadata(&prefix).err().map(|e| ("stat", e))
                    },
                    _ => None,
                };
                if let Some((syscall, error)) = failure {
                    return ResolutionError {
                        error,
                        syscall,
                        path: prefix.to_string_lossy().into_owned(),
                    };
                }
            }
        }
        ResolutionError {
            error,
            path,
            syscall: if NATIVE { SYSCALL } else { "lstat" },
        }
    })
}

async fn do_canonicalize_async<const NATIVE: bool>(
    path: String,
) -> std::result::Result<String, ResolutionError> {
    let _event = crate::trace::request("realpath");
    tokio::task::spawn_blocking(move || resolve::<NATIVE>(path))
        .await
        .unwrap_or_else(|e| {
            Err(ResolutionError {
                error: io::Error::other(e),
                syscall: SYSCALL,
                path: String::new(),
            })
        })
}

/// `fs.realpathSync(path[, options])`
pub fn realpath_sync<'js, const NATIVE: bool>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.realpath");
    let options = parse_options(&ctx, options.0)?;
    let path = prepare_path::<NATIVE>(path_from_value(&ctx, path)?)?;
    match resolve::<NATIVE>(path) {
        Ok(resolved) => encode_realpath_result(&ctx, resolved, &options),
        Err(err) => Err(crate::errors::sync_error(
            &ctx,
            err.error,
            err.syscall,
            &err.path,
            "realpathSync",
        )),
    }
}

/// `fs.promises.realpath(path[, options])` / `fs/promises.realpath`
pub async fn realpath_promises<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let options = parse_options(&ctx, options.0)?;
    let path = path_from_value(&ctx, path)?;
    match do_canonicalize_async::<true>(path).await {
        Ok(resolved) => encode_realpath_result(&ctx, resolved, &options),
        Err(err) => Err(crate::errors::promise_error(
            &ctx,
            err.error,
            err.syscall,
            &err.path,
            "realpath",
        )),
    }
}

/// Callback-style `fs.realpath(path[, options], callback)`.
pub fn realpath<'js, const NATIVE: bool>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let mut args = args.0.into_iter();
    let options = args.next();
    let (options_value, callback) = if options.as_ref().is_some_and(Value::is_function) {
        (None, options)
    } else {
        (options, args.next())
    };
    let callback = callback
        .as_ref()
        .and_then(Value::as_function)
        .cloned()
        .ok_or_else(|| lexe_utils::error::invalid_arg(&ctx, "cb", "function", callback.as_ref()))?;

    // Validate options before spawning I/O so illegal encodings throw synchronously.
    let options = parse_options(&ctx, options_value)?;
    let path = prepare_path::<NATIVE>(path_from_value(&ctx, path)?)?;
    let callback = FsCallback::new(&ctx, callback)?;
    ctx.clone().spawn_exit_simple(async move {
        if !NATIVE {
            if let Some(denied) = lexe_utils::permissions::read_denial(&ctx, &path)? {
                return callback.finish(&ctx, Err(denied));
            }
        }
        match do_canonicalize_async::<NATIVE>(path).await {
            Ok(resolved) => {
                let result = encode_realpath_result(&ctx, resolved, &options)?;
                callback.finish(&ctx, Ok(result))?;
            },
            Err(err) => {
                let exception = create_fs_error(&ctx, err.error, err.syscall, &err.path)?;
                callback.finish(&ctx, Err(exception))?;
            },
        }
        Ok(())
    });

    Ok(())
}
