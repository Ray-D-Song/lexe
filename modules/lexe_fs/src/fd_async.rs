// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! The asynchronous fd family: `fs.read`, `fs.write`, `fs.fstat`,
//! `fs.ftruncate`, `fs.fchmod`, `fs.fchown`, `fs.fsync`, `fs.fdatasync`,
//! `fs.futimes`, `fs.readv`, `fs.writev`.
//!
//! These operate on the descriptor table in [`crate::fd_sync`], so a descriptor
//! opened through either path is visible to both and they share one file offset.

use crate::read::{prepare_read, ReadApi};
use rquickjs::{prelude::Rest, Ctx, Exception, Function, Result, Value};

use crate::errors::{defer_fs_callback, defer_fs_callback_2};
use crate::fd_sync::{
    collect_views, parse_position_lenient, prepare_fd_write, read_at, set_file_times_fd,
    throw_invalid_arg_type, utimes_value_to_secs, write_at,
};
use crate::stats::{metadata_to_stats, parse_stat_options};

/// Turn a completed operation's payload into the single value the callback gets.
trait IntoCbValue<'js> {
    fn into_cb_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>>;
}

impl<'js> IntoCbValue<'js> for () {
    fn into_cb_value(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_undefined(ctx.clone()))
    }
}

fn into_cb_value<'js, T: IntoCbValue<'js>>(ctx: &Ctx<'js>, value: T) -> Result<Value<'js>> {
    value.into_cb_value(ctx)
}

fn extract_exception<'js>(ctx: &Ctx<'js>) -> Result<Exception<'js>> {
    let thrown = ctx.catch();
    Exception::from_value(thrown).map_err(|_| throw_invalid_arg_type(ctx, "callback error"))
}

/// Report a 2-arg `(err, value)` callback via `defer_fs_callback`.
fn report<'js>(ctx: &Ctx<'js>, callback: Function<'js>, result: Result<Value<'js>>) -> Result<()> {
    match result {
        Ok(value) => defer_fs_callback(ctx, callback, None, Some(value)),
        Err(_err) => {
            let exception = extract_exception(ctx)?;
            defer_fs_callback(ctx, callback, Some(exception), None)
        },
    }
}

/// Report a 3-arg `(err, v1, v2)` callback via `defer_fs_callback_2` (or `(err)` on Err).
fn report_2<'js>(
    ctx: &Ctx<'js>,
    callback: Function<'js>,
    result: Result<(Value<'js>, Value<'js>)>,
) -> Result<()> {
    match result {
        Ok((v1, v2)) => defer_fs_callback_2(ctx, callback, v1, v2),
        Err(_err) => {
            let exception = extract_exception(ctx)?;
            defer_fs_callback(ctx, callback, Some(exception), None)
        },
    }
}

/// Split the trailing callback off an argument list.
fn take_callback<'js>(ctx: &Ctx<'js>, args: &mut Vec<Value<'js>>) -> Result<Function<'js>> {
    args.pop()
        .and_then(Value::into_function)
        .ok_or_else(|| throw_invalid_arg_type(ctx, "The \"cb\" argument must be of type function"))
}

/// `fs.read(fd, ...[, options], cb)` supporting all Node overloads.
pub fn read_callback<'js>(ctx: Ctx<'js>, fd: Value<'js>, mut args: Rest<Value<'js>>) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let callback = take_callback(&ctx, &mut args.0)?;
    let ctx = &ctx;
    let first = args.0.first();
    let rest = args.0.get(1..).unwrap_or_default();
    let mut request = prepare_read(ctx, ReadApi::Callback, first, rest)?;
    let original = request.buffer.as_value().clone();
    let result = if request.length == 0 {
        Ok(0)
    } else {
        let dst =
            crate::fd_sync::read_target(ctx, &mut request.buffer, request.offset, request.length)?;
        crate::fd_sync::with_fd(ctx, fd, "read", |entry| {
            read_at(&mut entry.file, dst, request.position)
        })
    }
    .map(|read| (Value::new_int(ctx.clone(), read as i32), original));
    report_2(ctx, callback, result)
}

/// `fs.write(fd, buffer[, offset[, length[, position]]], cb)` /
/// `fs.write(fd, buffer[, options], cb)` /
/// `fs.write(fd, string[, position[, encoding]], cb)`.
pub fn write_callback<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    mut args: Rest<Value<'js>>,
) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let callback = take_callback(&ctx, &mut args.0)?;
    let mut args = args.0.into_iter();
    let data = args
        .next()
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    // Argument errors throw before returning. Only descriptor and I/O failures
    // go through the callback, just as a successful write does.
    let (bytes, pos) = prepare_fd_write(&ctx, &data, args.next(), args.next(), args.next())?;
    let result = crate::fd_sync::with_fd(&ctx, fd, "write", |entry| {
        write_at(&mut entry.file, &bytes, pos)
    })
    .map(|n| (Value::new_int(ctx.clone(), n as i32), data));
    report_2(&ctx, callback, result)
}

/// `fs.readv(fd, buffers[, position], cb)`.
pub fn readv_callback<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    mut args: Rest<Value<'js>>,
) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let callback = take_callback(&ctx, &mut args.0)?;
    let mut args = args.0.into_iter();
    let buffers = args
        .next()
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let views = collect_views(&ctx, &buffers)?;
    let pos = parse_position_lenient(args.next().as_ref());
    let res = crate::fd_sync::readv_views(&ctx, fd, views, pos)
        .map(|total| (Value::new_int(ctx.clone(), total as i32), buffers));
    report_2(&ctx, callback, res)
}

/// `fs.writev(fd, buffers[, position], cb)`. Reports the total bytes written and `buffers`.
pub fn writev_callback<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    mut args: Rest<Value<'js>>,
) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let callback = take_callback(&ctx, &mut args.0)?;
    let mut args = args.0.into_iter();
    let buffers = args
        .next()
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let views = collect_views(&ctx, &buffers)?;
    let pos = parse_position_lenient(args.next().as_ref());
    let result = crate::fd_sync::writev_views(&ctx, fd, &views, pos)
        .map(|bytes| (Value::new_int(ctx.clone(), bytes as i32), buffers));
    report_2(&ctx, callback, result)
}

/// `fs.fstat(fd[, options], cb)`.
pub fn fstat_callback<'js>(ctx: Ctx<'js>, fd: i32, args: Rest<Value<'js>>) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let opts = parse_stat_options(rest.into_iter().next());
    let result = crate::fd_sync::with_fd(&ctx, fd, "fstat", |entry| entry.file.metadata())
        .and_then(|metadata| metadata_to_stats(&ctx, metadata, opts.bigint));
    report(&ctx, callback, result)
}

/// `fs.ftruncate(fd[, len], cb)`.
pub fn ftruncate_callback<'js>(
    ctx: Ctx<'js>,
    fd: Value<'js>,
    mut args: Rest<Value<'js>>,
) -> Result<()> {
    let fd = crate::validate::fd(&ctx, &fd)?;
    let len = crate::validate::length(&ctx, args.0.first().filter(|v| !v.is_function()))?;
    let callback = take_callback(&ctx, &mut args.0)?;
    let result = crate::fd_sync::with_fd(&ctx, fd, "ftruncate", |entry| entry.file.set_len(len));
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}

/// `fs.fchmod(fd, mode, cb)`.
pub fn fchmod_callback<'js>(
    ctx: Ctx<'js>,
    fd: i32,
    mode: u32,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let result = crate::fd_sync::fchmod_sync(ctx.clone(), fd, mode);
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}

/// `fs.fchown(fd, uid, gid, cb)`.
pub fn fchown_callback<'js>(
    ctx: Ctx<'js>,
    fd: i32,
    uid: u32,
    gid: u32,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let result = crate::fd_sync::fchown_sync(ctx.clone(), fd, uid, gid);
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}

/// `fs.fsync(fd, cb)`.
pub fn fsync_callback<'js>(ctx: Ctx<'js>, fd: i32, args: Rest<Value<'js>>) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let result = crate::fd_sync::with_fd(&ctx, fd, "fsync", |entry| entry.file.sync_all());
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}

/// `fs.fdatasync(fd, cb)`.
pub fn fdatasync_callback<'js>(ctx: Ctx<'js>, fd: i32, args: Rest<Value<'js>>) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let result = crate::fd_sync::with_fd(&ctx, fd, "fdatasync", |entry| entry.file.sync_data());
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}

/// `fs.futimes(fd, atime, mtime, cb)`.
pub fn futimes_callback<'js>(
    ctx: Ctx<'js>,
    fd: i32,
    atime: Value<'js>,
    mtime: Value<'js>,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let mut rest = args.0;
    let callback = take_callback(&ctx, &mut rest)?;
    let result = (|| -> Result<()> {
        let atime_secs = utimes_value_to_secs(&ctx, atime)?;
        let mtime_secs = utimes_value_to_secs(&ctx, mtime)?;
        crate::fd_sync::with_fd(&ctx, fd, "futimes", |entry| {
            set_file_times_fd(&entry.file, atime_secs, mtime_secs)
        })
    })();
    report(&ctx, callback, result.and_then(|v| into_cb_value(&ctx, v)))
}
