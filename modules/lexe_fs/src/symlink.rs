// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::io;

use lexe_utils::permissions::{ensure_fs_read, ensure_fs_write, is_enabled};
use rquickjs::{function::Opt, Ctx, Result, Value};

fn symlink_blocking(target: &str, path: &str, type_value: Option<String>) -> io::Result<()> {
    #[cfg(unix)]
    {
        _ = type_value;
        std::os::unix::fs::symlink(target, path)
    }
    #[cfg(windows)]
    {
        let type_str = match type_value.as_deref() {
            Some(t @ ("file" | "dir" | "junction")) => t,
            _ => {
                if std::fs::metadata(target)
                    .map(|m| m.is_dir())
                    .unwrap_or(false)
                {
                    "dir"
                } else {
                    "file"
                }
            },
        };
        match type_str {
            "junction" => junction::create(target, path),
            "dir" => std::os::windows::fs::symlink_dir(target, path),
            _ => std::os::windows::fs::symlink_file(target, path),
        }
    }
}

pub fn symlink_type(ctx: Ctx<'_>, value: Opt<Value<'_>>) -> Result<Option<String>> {
    let Some(value) = value.0.filter(|v| !v.is_null() && !v.is_undefined()) else {
        return Ok(None);
    };
    if let Some(text) = value.as_string() {
        let kind = text.to_string()?;
        if matches!(kind.as_str(), "dir" | "file" | "junction") {
            return Ok(Some(kind));
        }
    }
    Err(crate::fd_sync::throw_invalid_arg_value(
        &ctx,
        "The argument 'type' is invalid",
    ))
}

fn authorize(ctx: &Ctx<'_>, target: &str, path: &str) -> Result<()> {
    if is_enabled() {
        if !std::path::Path::new(target).is_absolute() {
            return Err(lexe_utils::error::with_code(ctx, rquickjs::Exception::throw_message(
                ctx, "Access to a relative symbolic link target is not allowed with the permission model",
            ), "ERR_ACCESS_DENIED"));
        }
        ensure_fs_read(ctx, target)?;
        ensure_fs_write(ctx, target)?;
        ensure_fs_write(ctx, path)?;
    }
    Ok(())
}

pub async fn symlink<'js>(
    ctx: Ctx<'js>,
    target: Value<'js>,
    path: Value<'js>,
    type_value: Opt<Value<'js>>,
) -> Result<()> {
    let _event = crate::trace::request("symlink");
    let target = crate::realpath::named_path(&ctx, target, "target")?;
    let path = crate::realpath::validated_path(&ctx, path)?;
    authorize(&ctx, &target, &path)?;
    let path_clone = path.clone();
    let type_value = symlink_type(ctx.clone(), type_value)?;

    let (target, result) = tokio::task::spawn_blocking(move || {
        let result = symlink_blocking(&target, &path_clone, type_value);
        (target, result)
    })
    .await
    .map_err(io::Error::other)?;
    result.map_err(|e| crate::errors::throw_fs_dest_error(&ctx, e, "symlink", &target, &path))
}

pub fn symlink_sync<'js>(
    ctx: Ctx<'js>,
    target: Value<'js>,
    path: Value<'js>,
    type_value: Opt<Value<'js>>,
) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.symlink");
    let target = crate::realpath::named_path(&ctx, target, "target")?;
    let path = crate::realpath::validated_path(&ctx, path)?;
    authorize(&ctx, &target, &path)?;
    symlink_blocking(&target, &path, symlink_type(ctx.clone(), type_value)?)
        .map_err(|e| crate::errors::throw_fs_dest_error(&ctx, e, "symlink", &target, &path))
}
