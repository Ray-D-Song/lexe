// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! `fs/promises` entries that were missing: link/symlink/readlink, truncate,
//! chown/lchown, and utimes/lutimes. Each one has a sync twin so `fs` and
//! `fs/promises` stay consistent.

use lexe_utils::result::ResultExt;
use rquickjs::{function::Opt, Ctx, IntoJs, Result};

use crate::fd_sync::throw_out_of_range;

fn throw_copyfile_error(
    ctx: &Ctx<'_>,
    err: std::io::Error,
    src: &str,
    dest: &str,
) -> rquickjs::Error {
    match crate::errors::create_fs_error(ctx, err, "copyfile", src) {
        Ok(exc) => {
            let _ = exc.as_object().set("dest", dest);
            exc.throw()
        },
        Err(e) => e,
    }
}

fn validate_copyfile_mode(ctx: &Ctx<'_>, mode: Opt<rquickjs::Value<'_>>) -> Result<i32> {
    let val = match mode.0 {
        None => 0,
        Some(v) if v.is_null() || v.is_undefined() => 0,
        Some(v) => v
            .as_number()
            .filter(|n| n.is_finite() && n.fract() == 0.0)
            .map(|n| n as i32)
            .ok_or_else(|| {
                crate::fd_sync::throw_invalid_arg_type(
                    ctx,
                    "The \"mode\" argument must be of type number",
                )
            })?,
    };
    if !(0..=7).contains(&val) {
        return Err(throw_out_of_range(
            ctx,
            &format!(
                "The value of \"mode\" is out of range. It must be >= 0 && <= 7. Received {val}"
            ),
        ));
    }
    Ok(val)
}

#[cfg(target_os = "macos")]
fn macos_clonefile(src: &str, dest: &str) -> std::io::Result<()> {
    extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
            -> libc::c_int;
    }
    let c_src = std::ffi::CString::new(src)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    let c_dst = std::ffi::CString::new(dest)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path"))?;
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// cp replaces a directory entry, whereas copyFile writes through an existing
// file descriptor. Staging next to the destination keeps other hard links
// intact, and leaves the old entry in place if the copy fails.
fn copy_file_impl<const REPLACE: bool>(src: &str, dest: &str, flags: i32) -> std::io::Result<()> {
    if !REPLACE {
        return copy_to_path(src, dest, flags);
    }
    let staging = std::path::Path::new(dest)
        .with_file_name(format!(".lexe-cp-{:032x}", rand::random::<u128>()));
    let staging = staging.to_str().ok_or(std::io::ErrorKind::InvalidInput)?;
    copy_to_path(src, staging, flags | 1)?;
    let result = std::fs::rename(staging, dest);
    if result.is_err() {
        let _ = std::fs::remove_file(staging);
    }
    result
}

// Compare open handles before truncating. String comparisons miss hard links,
// symlink aliases and a destination replaced between a stat and an open.
fn copy_to_path(src: &str, dest: &str, flags: i32) -> std::io::Result<()> {
    use same_file::Handle;
    use std::fs::{File, OpenOptions};

    let exclusive = flags & 1 != 0;
    let input = Handle::from_file(File::open(src)?)?;
    let metadata = input.as_file().metadata()?;
    if metadata.is_dir() {
        return Err(std::io::ErrorKind::IsADirectory.into());
    }
    #[cfg(target_os = "macos")]
    if flags & 6 != 0 {
        // clonefile never overwrites an existing name. Don't unlink it first.
        match macos_clonefile(src, dest) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && !exclusive => {},
            Err(err)
                if flags & 4 != 0
                    || exclusive && err.kind() == std::io::ErrorKind::AlreadyExists =>
            {
                return Err(err)
            },
            Err(_) => {},
        }
    }
    if exclusive && flags & 4 != 0 && std::fs::symlink_metadata(dest).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    if flags & 4 != 0 {
        // A forced clone may never silently degrade to a byte copy.
        if !exclusive && same_file::is_same_file(src, dest).unwrap_or(false) {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        return Err(std::io::Error::from_raw_os_error(libc::ENOSYS));
        #[cfg(all(unix, not(target_os = "macos")))]
        return Err(std::io::Error::from_raw_os_error(libc::ENOTSUP));
        #[cfg(not(unix))]
        return Err(std::io::ErrorKind::Unsupported.into());
    }
    let output = OpenOptions::new()
        .write(true)
        .create(true)
        .create_new(exclusive)
        .truncate(false)
        .open(dest)?;
    let result = (|| {
        let output = Handle::from_file(output)?;
        if input == output {
            return Ok(());
        }
        let mut dst = output.as_file();
        if !exclusive && dst.metadata()?.is_file() {
            dst.set_len(0)?;
        }
        std::io::copy(&mut input.as_file(), &mut dst)?;
        let _ = dst.set_permissions(metadata.permissions());
        Ok(())
    })();
    if exclusive && result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

pub fn copy_file_sync<'js, const REPLACE: bool>(
    ctx: Ctx<'js>,
    src: String,
    dest: String,
    mode: Opt<rquickjs::Value<'js>>,
) -> Result<()> {
    lexe_utils::permissions::ensure_fs_read(&ctx, &src)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &dest)?;
    copy_file_impl::<REPLACE>(&src, &dest, validate_copyfile_mode(&ctx, mode)?)
        .map_err(|err| throw_copyfile_error(&ctx, err, &src, &dest))
}

pub async fn copy_file<'js, const REPLACE: bool>(
    ctx: Ctx<'js>,
    src: String,
    dest: String,
    mode: Opt<rquickjs::Value<'js>>,
) -> Result<()> {
    lexe_utils::permissions::ensure_fs_read(&ctx, &src)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &dest)?;
    let flags = validate_copyfile_mode(&ctx, mode)?;
    let (src, dest, result) = tokio::task::spawn_blocking(move || {
        let result = copy_file_impl::<REPLACE>(&src, &dest, flags);
        (src, dest, result)
    })
    .await
    .or_throw(&ctx)?;
    result.map_err(|err| throw_copyfile_error(&ctx, err, &src, &dest))
}

#[cfg(unix)]
fn same_entry(src: &str, dest: &str, follow: bool) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    // Compare directory entries, including dangling symlinks, without opening
    // devices, pipes or files that we may have no permission to read.
    let a = std::fs::symlink_metadata(src)?;
    let b = std::fs::symlink_metadata(dest)?;
    if a.dev() == b.dev() && a.ino() == b.ino() {
        return Ok(true);
    }
    if follow && (a.is_symlink() || b.is_symlink()) {
        let a = std::fs::metadata(src)?;
        let b = std::fs::metadata(dest)?;
        return Ok(a.dev() == b.dev() && a.ino() == b.ino());
    }
    Ok(false)
}

#[cfg(not(unix))]
fn same_entry(src: &str, dest: &str, _follow: bool) -> std::io::Result<bool> {
    same_file::is_same_file(src, dest)
}

/// Fail closed on aliases, including a directory copied into one of its descendants.
pub(crate) fn cp_conflict(
    ctx: Ctx<'_>,
    src: String,
    dest: String,
    is_dir: bool,
    follow: bool,
    both_links: bool,
) -> Result<Option<&'static str>> {
    use std::path::Path;
    const INVALID: Option<&str> = Some("ERR_FS_CP_EINVAL");
    lexe_utils::permissions::ensure_fs_read(&ctx, &src)?;
    lexe_utils::permissions::ensure_fs_write(&ctx, &dest)?;
    if src == dest {
        return Ok(INVALID);
    }
    match same_entry(&src, &dest, follow) {
        Ok(true) => return Ok(INVALID),
        Ok(false) => {},
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(e).or_throw(&ctx),
    }
    // Two links can name related directories even if neither entry itself is
    // a directory. Never replace an ancestor link needed to resolve the source.
    if is_dir || both_links {
        let source = std::fs::canonicalize(&src)
            .map_err(|e| crate::errors::throw_fs_error(&ctx, e, "realpath", &src))?;
        if both_links && !source.is_dir() {
            return Ok(None);
        }
        let target = std::path::absolute(Path::new(&dest)).or_throw(&ctx)?;
        for ancestor in target.ancestors() {
            match std::fs::canonicalize(ancestor) {
                Ok(dir) if dir.starts_with(&source) => return Ok(INVALID),
                Ok(dir) if both_links && source.starts_with(&dir) => {
                    return Ok(Some("ERR_FS_CP_SYMLINK_TO_SUBDIRECTORY"))
                },
                Ok(_) => break,
                Err(e) if both_links && e.kind() == std::io::ErrorKind::NotFound => break,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).or_throw(&ctx),
            }
        }
    }
    Ok(None)
}

/// `fs.promises.link(existingPath, newPath)`.
pub async fn link(ctx: Ctx<'_>, existing: String, new_path: String) -> Result<()> {
    tokio::fs::hard_link(&existing, &new_path)
        .await
        .or_throw_msg(&ctx, &format!("link {existing} -> {new_path}"))?;
    Ok(())
}

pub fn link_sync(ctx: Ctx<'_>, existing: String, new_path: String) -> Result<()> {
    std::fs::hard_link(&existing, &new_path)
        .or_throw_msg(&ctx, &format!("link {existing} -> {new_path}"))?;
    Ok(())
}

/// `fs.promises.readlink(path[, options])`.
///
/// Returns a string by default, or a Buffer when `options.encoding` is
/// `"buffer"`, matching Node.
pub async fn readlink(ctx: Ctx<'_>, path: String, as_buffer: bool) -> Result<rquickjs::Value<'_>> {
    let target = tokio::fs::read_link(&path)
        .await
        .or_throw_msg(&ctx, &format!("readlink {path}"))?;
    let text = target.to_string_lossy().into_owned();
    if as_buffer {
        lexe_buffer::Buffer(text.into_bytes()).into_js(&ctx)
    } else {
        text.into_js(&ctx)
    }
}

pub fn readlink_sync(ctx: Ctx<'_>, path: String, as_buffer: bool) -> Result<rquickjs::Value<'_>> {
    let target = std::fs::read_link(&path).or_throw_msg(&ctx, &format!("readlink {path}"))?;
    let text = target.to_string_lossy().into_owned();
    if as_buffer {
        lexe_buffer::Buffer(text.into_bytes()).into_js(&ctx)
    } else {
        text.into_js(&ctx)
    }
}

/// `fs.promises.truncate(path[, len])`.
pub async fn truncate(ctx: Ctx<'_>, path: String, len: Option<u64>) -> Result<()> {
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .await
        .or_throw_msg(&ctx, &format!("truncate {path}"))?;
    file.set_len(len.unwrap_or(0))
        .await
        .or_throw_msg(&ctx, &format!("truncate {path}"))?;
    Ok(())
}

pub fn truncate_sync(ctx: Ctx<'_>, path: String, len: Option<u64>) -> Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .or_throw_msg(&ctx, &format!("truncate {path}"))?;
    file.set_len(len.unwrap_or(0))
        .or_throw_msg(&ctx, &format!("truncate {path}"))?;
    Ok(())
}

/// `fs.promises.chown(path, uid, gid)`.
pub async fn chown(ctx: Ctx<'_>, path: String, uid: u32, gid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        let c_path = std::ffi::CString::new(path.as_str())
            .or_throw_msg(&ctx, "chown: path contains a NUL byte")?;
        // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
        let rc = unsafe { libc::chown(c_path.as_ptr(), uid, gid) };
        if rc != 0 {
            let err: Result<()> = Err::<(), _>(std::io::Error::last_os_error())
                .or_throw_msg(&ctx, &format!("chown {path}"));
            return err;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        // Windows has no chown; Node reports ENOSYS here.
        let _ = (uid, gid);
        Err(rquickjs::Exception::throw_message(
            &ctx,
            &format!("chown {path}: ENOSYS"),
        ))
    }
}

pub fn chown_sync(ctx: Ctx<'_>, path: String, uid: u32, gid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::chown;
        chown(&path, Some(uid), Some(gid)).or_throw_msg(&ctx, &format!("chown {path}"))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid);
        Err(rquickjs::Exception::throw_message(
            &ctx,
            &format!("chown {path}: ENOSYS"),
        ))
    }
}

/// `fs.promises.lchown(path, uid, gid)` — `chown` without following symlinks.
pub async fn lchown(ctx: Ctx<'_>, path: String, uid: u32, gid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        let c_path = std::ffi::CString::new(path.as_str())
            .or_throw_msg(&ctx, "lchown: path contains a NUL byte")?;
        // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
        let rc = unsafe { libc::lchown(c_path.as_ptr(), uid, gid) };
        if rc != 0 {
            let err: Result<()> = Err::<(), _>(std::io::Error::last_os_error())
                .or_throw_msg(&ctx, &format!("lchown {path}"));
            return err;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid);
        Err(rquickjs::Exception::throw_message(
            &ctx,
            &format!("lchown {path}: ENOSYS"),
        ))
    }
}

pub fn lchown_sync(ctx: Ctx<'_>, path: String, uid: u32, gid: u32) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::lchown;
        lchown(&path, Some(uid), Some(gid)).or_throw_msg(&ctx, &format!("lchown {path}"))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid);
        Err(rquickjs::Exception::throw_message(
            &ctx,
            &format!("lchown {path}: ENOSYS"),
        ))
    }
}

/// `fs.promises.utimes(path, atime, mtime)`; times are seconds (number) or Date.
pub async fn utimes(ctx: Ctx<'_>, path: String, atime: f64, mtime: f64) -> Result<()> {
    utimes_impl(&ctx, &path, atime, mtime, true)
}

pub fn utimes_sync(ctx: Ctx<'_>, path: String, atime: f64, mtime: f64) -> Result<()> {
    utimes_impl(&ctx, &path, atime, mtime, true)
}

/// `fs.promises.lutimes(path, atime, mtime)` — `utimes` without following
/// symlinks.
pub async fn lutimes(ctx: Ctx<'_>, path: String, atime: f64, mtime: f64) -> Result<()> {
    utimes_impl(&ctx, &path, atime, mtime, false)
}

pub fn lutimes_sync(ctx: Ctx<'_>, path: String, atime: f64, mtime: f64) -> Result<()> {
    utimes_impl(&ctx, &path, atime, mtime, false)
}

fn utimes_impl(ctx: &Ctx<'_>, path: &str, atime: f64, mtime: f64, follow: bool) -> Result<()> {
    #[cfg(unix)]
    {
        let syscall = if follow { "utimes" } else { "lutimes" };
        let c_path = std::ffi::CString::new(path)
            .or_throw_msg(ctx, &format!("{syscall}: path contains a NUL byte"))?;
        let to_ts = |secs: f64| {
            let s = secs.max(0.0);
            libc::timespec {
                tv_sec: s as libc::time_t,
                tv_nsec: (s.fract() * 1_000_000_000.0) as _,
            }
        };
        let times = [to_ts(atime), to_ts(mtime)];
        let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
        let rc = unsafe { libc::utimensat(libc::AT_FDCWD, c_path.as_ptr(), times.as_ptr(), flags) };
        if rc != 0 {
            return Err::<(), _>(std::io::Error::last_os_error())
                .or_throw_msg(ctx, &format!("{syscall} {path}"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = follow;
        use std::time::{Duration, UNIX_EPOCH};
        let at = UNIX_EPOCH + Duration::from_secs_f64(atime.max(0.0));
        let mt = UNIX_EPOCH + Duration::from_secs_f64(mtime.max(0.0));
        let times = std::fs::FileTimes::new().set_accessed(at).set_modified(mt);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .or_throw_msg(ctx, &format!("utimes {path}"))?;
        file.set_times(times)
            .or_throw_msg(ctx, &format!("utimes {path}"))?;
        Ok(())
    }
}

/// `fs.promises.glob(pattern[, options])` — an async iterator of matching paths.
///
/// Node's `glob` walks the tree and applies a glob matcher. This implements the
/// common forms (`*`, `**`, `?`, character classes via `glob_match`) on top of
/// the same directory walker the rest of this module uses, and yields paths
/// relative to `cwd`, as Node does.
pub fn glob_pattern_to_matcher(pattern: &str) -> GlobMatcher {
    GlobMatcher::new(pattern)
}

/// Minimal glob matcher: `**` crosses separators, `*` and `?` do not, `[...]`
/// is a character class, and `{a,b}` alternates.
pub struct GlobMatcher {
    pattern: String,
}

impl GlobMatcher {
    pub fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.to_string(),
        }
    }

    pub fn is_match(&self, path: &str) -> bool {
        glob_match(self.pattern.as_bytes(), path.as_bytes())
    }
}

fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    if pattern.is_empty() {
        return text.is_empty();
    }
    match pattern[0] {
        b'*' => {
            // `**` also crosses path separators.
            let double = pattern.len() > 1 && pattern[1] == b'*';
            let rest = if double {
                // Skip `**` and an immediately following `/`.
                let mut r = &pattern[2..];
                if r.first() == Some(&b'/') {
                    r = &r[1..];
                }
                r
            } else {
                &pattern[1..]
            };
            if double {
                if glob_match(rest, text) {
                    return true;
                }
                for i in 0..text.len() {
                    if glob_match(rest, &text[i + 1..]) {
                        return true;
                    }
                }
                return false;
            }
            for i in 0..=text.len() {
                if text[..i].contains(&b'/') {
                    break;
                }
                if glob_match(rest, &text[i..]) {
                    return true;
                }
            }
            false
        },
        b'?' => !text.is_empty() && text[0] != b'/' && glob_match(&pattern[1..], &text[1..]),
        b'[' => {
            // Character class; `!` or `^` negates, `a-z` is a range.
            if text.is_empty() {
                return false;
            }
            let mut idx = 1;
            let negate = matches!(pattern.get(idx), Some(b'!') | Some(b'^'));
            if negate {
                idx += 1;
            }
            let mut matched = false;
            while idx < pattern.len() && pattern[idx] != b']' {
                if idx + 2 < pattern.len() && pattern[idx + 1] == b'-' && pattern[idx + 2] != b']' {
                    if text[0] >= pattern[idx] && text[0] <= pattern[idx + 2] {
                        matched = true;
                    }
                    idx += 3;
                } else {
                    if text[0] == pattern[idx] {
                        matched = true;
                    }
                    idx += 1;
                }
            }
            if idx >= pattern.len() {
                // Unterminated class: treat `[` literally.
                return text[0] == b'[' && glob_match(&pattern[1..], &text[1..]);
            }
            matched != negate && glob_match(&pattern[idx + 1..], &text[1..])
        },
        b'{' => {
            // Alternation: split on top-level commas.
            let mut depth = 0;
            let mut end = None;
            for (i, &b) in pattern.iter().enumerate().skip(1) {
                match b {
                    b'{' => depth += 1,
                    b'}' if depth == 0 => {
                        end = Some(i);
                        break;
                    },
                    b'}' => depth -= 1,
                    _ => {},
                }
            }
            let Some(end) = end else {
                return text.first() == Some(&b'{') && glob_match(&pattern[1..], &text[1..]);
            };
            let body = &pattern[1..end];
            let rest = &pattern[end + 1..];
            let mut start = 0;
            let mut depth = 0;
            for i in 0..=body.len() {
                if i == body.len() || (body[i] == b',' && depth == 0) {
                    let mut alt = body[start..i].to_vec();
                    alt.extend_from_slice(rest);
                    if glob_match(&alt, text) {
                        return true;
                    }
                    start = i + 1;
                } else if body[i] == b'{' {
                    depth += 1;
                } else if body[i] == b'}' {
                    depth -= 1;
                }
            }
            false
        },
        c => !text.is_empty() && text[0] == c && glob_match(&pattern[1..], &text[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::glob_match;

    fn m(p: &str, t: &str) -> bool {
        glob_match(p.as_bytes(), t.as_bytes())
    }

    #[test]
    fn star_does_not_cross_separator() {
        assert!(m("*.js", "a.js"));
        assert!(!m("*.js", "src/a.js"));
    }

    #[test]
    fn double_star_crosses_separators() {
        assert!(m("**/*.js", "src/deep/a.js"));
        assert!(m("**/*.js", "a.js"));
    }

    #[test]
    fn question_and_class() {
        assert!(m("a?c", "abc"));
        assert!(!m("a?c", "a/c"));
        assert!(m("[abc]x", "bx"));
        assert!(!m("[!abc]x", "bx"));
    }

    #[test]
    fn braces_alternate() {
        assert!(m("*.{js,ts}", "a.ts"));
        assert!(!m("*.{js,ts}", "a.rs"));
    }
}
