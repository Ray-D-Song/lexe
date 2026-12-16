#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use lexe_buffer::ArrayBufferView;
use lexe_utils::result::ResultExt;
use rquickjs::{Ctx, Exception, FromJs, Result, Value};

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
    if let Some(s) = val.as_string() {
        return Ok(PathBuf::from(s.to_string()?));
    }
    if let Ok(view) = ArrayBufferView::from_js(ctx, val.clone()) {
        let bytes = view.as_bytes().or_throw_msg(ctx, "Buffer is detached")?;
        #[cfg(unix)]
        {
            return Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
        }
        #[cfg(not(unix))]
        {
            return Ok(PathBuf::from(String::from_utf8_lossy(bytes).into_owned()));
        }
    }
    if let Some(obj) = val.as_object() {
        if let Ok(href) = obj.get::<_, String>("href") {
            if let Some(rest) = href.strip_prefix("file://") {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Err(Exception::throw_type(
        ctx,
        &format!(
            "The \"{arg_name}\" argument must be of type string or an instance of Buffer or URL"
        ),
    ))
}

pub async fn rename<'js>(ctx: Ctx<'js>, old_path: Value<'js>, new_path: Value<'js>) -> Result<()> {
    let old_buf = path_like_to_pathbuf(&ctx, old_path, "oldPath")?;
    let new_buf = path_like_to_pathbuf(&ctx, new_path, "newPath")?;
    let old_str = old_buf.to_string_lossy().into_owned();
    let new_str = new_buf.to_string_lossy().into_owned();
    lexe_utils::permissions::ensure_fs_write(&ctx, &old_str)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &new_str)?;
    tokio::fs::rename(&old_buf, &new_buf)
        .await
        .or_throw_msg(&ctx, &rename_error(&old_str, &new_str))?;
    Ok(())
}

pub fn rename_sync<'js>(ctx: Ctx<'js>, old_path: Value<'js>, new_path: Value<'js>) -> Result<()> {
    let old_buf = path_like_to_pathbuf(&ctx, old_path, "oldPath")?;
    let new_buf = path_like_to_pathbuf(&ctx, new_path, "newPath")?;
    let old_str = old_buf.to_string_lossy().into_owned();
    let new_str = new_buf.to_string_lossy().into_owned();
    lexe_utils::permissions::ensure_fs_write(&ctx, &old_str)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &new_str)?;
    std::fs::rename(&old_buf, &new_buf)
        .or_throw_msg(&ctx, &rename_error(&old_str, &new_str))?;
    Ok(())
}
