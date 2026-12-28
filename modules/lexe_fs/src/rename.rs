use std::path::PathBuf;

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

fn paths<'js>(ctx: &Ctx<'js>, old: Value<'js>, new: Value<'js>) -> Result<(PathBuf, PathBuf)> {
    let from = crate::realpath::os_path(ctx, old, "oldPath")?;
    let to = crate::realpath::os_path(ctx, new, "newPath")?;
    crate::realpath::authorize(ctx, &from, true)?;
    crate::realpath::authorize(ctx, &to, true)?;
    Ok((from, to))
}

async fn run(ctx: Ctx<'_>, (from, to): (PathBuf, PathBuf)) -> Result<()> {
    let _event = crate::trace::request("rename");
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
    let _event = crate::trace::sync("fs.sync.rename");
    let (from, to) = paths(&ctx, old, new)?;
    std::fs::rename(&from, &to).or_throw_msg(
        &ctx,
        &rename_error(&from.to_string_lossy(), &to.to_string_lossy()),
    )
}
