#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use lexe_utils::bytes::ObjectBytes;
use lexe_utils::result::ResultExt;
use rquickjs::{Ctx, Promise, Result, Value};

pub(crate) fn rename_error(from: &str, to: &str) -> String {
    [
        "Can't rename file/folder from \"",
        from,
        "\" to \"",
        to,
        "\"",
    ]
    .concat()
}

fn path_like_to_pathbuf<'js>(ctx: &Ctx<'js>, val: Value<'js>, arg_name: &str) -> Result<PathBuf> {
    // Preserve opaque Unix byte paths, but never coerce arbitrary views
    // or an object's href property into the name of a file to replace.
    #[cfg(unix)]
    if let Some(obj) = val.as_object() {
        if let Some(ObjectBytes::U8Array(view)) = ObjectBytes::from_array_buffer_view(obj)? {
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
    crate::realpath::named_path(ctx, val, arg_name).map(PathBuf::from)
}

fn paths<'js>(ctx: &Ctx<'js>, old: Value<'js>, new: Value<'js>) -> Result<(PathBuf, PathBuf)> {
    let from = path_like_to_pathbuf(ctx, old, "oldPath")?;
    let to = path_like_to_pathbuf(ctx, new, "newPath")?;
    lexe_utils::permissions::ensure_fs_write(ctx, &from.to_string_lossy())?;
    lexe_utils::permissions::ensure_fs_write(ctx, &to.to_string_lossy())?;
    Ok((from, to))
}

async fn run(ctx: Ctx<'_>, (from, to): (PathBuf, PathBuf)) -> Result<()> {
    tokio::fs::rename(&from, &to).await.or_throw_msg(
        &ctx,
        &rename_error(&from.to_string_lossy(), &to.to_string_lossy()),
    )
}

pub async fn rename<'js>(ctx: Ctx<'js>, old: Value<'js>, new: Value<'js>) -> Result<()> {
    let pair = paths(&ctx, old, new)?;
    run(ctx, pair).await
}

pub fn rename_callback<'js>(
    ctx: Ctx<'js>,
    old: Value<'js>,
    new: Value<'js>,
) -> Result<Promise<'js>> {
    let pair = paths(&ctx, old, new)?;
    Promise::wrap_future(&ctx, run(ctx.clone(), pair))
}

pub fn rename_sync<'js>(ctx: Ctx<'js>, old: Value<'js>, new: Value<'js>) -> Result<()> {
    let (from, to) = paths(&ctx, old, new)?;
    std::fs::rename(&from, &to).or_throw_msg(
        &ctx,
        &rename_error(&from.to_string_lossy(), &to.to_string_lossy()),
    )
}
