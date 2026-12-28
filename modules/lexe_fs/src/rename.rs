use std::path::PathBuf;

use crate::errors::throw_fs_dest_error;
use rquickjs::{Ctx, Promise, Result, Value};

fn paths<'js>(ctx: &Ctx<'js>, old: Value<'js>, new: Value<'js>) -> Result<(PathBuf, PathBuf)> {
    let from = crate::realpath::os_path(ctx, old, "oldPath")?;
    let to = crate::realpath::os_path(ctx, new, "newPath")?;
    Ok((from, to))
}

fn authorize(ctx: &Ctx<'_>, from: &std::path::Path, to: &std::path::Path) -> Result<()> {
    crate::realpath::authorize(ctx, from, false)?;
    crate::realpath::authorize(ctx, from, true)?;
    crate::realpath::authorize(ctx, to, true)
}

async fn run(ctx: Ctx<'_>, (from, to): (PathBuf, PathBuf)) -> Result<()> {
    authorize(&ctx, &from, &to)?;
    let _event = crate::trace::request("rename");
    tokio::fs::rename(&from, &to).await.map_err(|e| {
        throw_fs_dest_error(
            &ctx,
            e,
            "rename",
            &from.to_string_lossy(),
            &to.to_string_lossy(),
        )
    })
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
    authorize(&ctx, &from, &to)?;
    std::fs::rename(&from, &to).map_err(|e| {
        throw_fs_dest_error(
            &ctx,
            e,
            "rename",
            &from.to_string_lossy(),
            &to.to_string_lossy(),
        )
    })
}
