// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node.js `--permission` model (`--allow-fs-read`, `--allow-fs-write`,
//! `--allow-child-process`, `--allow-worker`, `--allow-addons`, `--allow-wasi`).

use std::path::{Component, PathBuf};
use std::sync::OnceLock;

use rquickjs::{Ctx, Error, Exception};

#[derive(Debug, Clone, Default)]
pub struct PermissionConfig {
    pub fs_read: Vec<String>,
    pub fs_write: Vec<String>,
    pub entry_files: Vec<String>,
    pub allow_child: bool,
    pub allow_worker: bool,
    pub allow_addon: bool,
    pub allow_wasi: bool,
}

enum Grant {
    All,
    Exact(PathBuf),
    Directory(PathBuf),
    Prefix(String),
}

struct Permissions {
    read: Vec<Grant>,
    read_targets: Vec<Grant>,
    write: Vec<Grant>,
    child: bool,
    worker: bool,
    addon: bool,
    wasi: bool,
}

static CONFIG: OnceLock<Permissions> = OnceLock::new();

// Resolve grants once, before user code can chdir. References are resolved
// against the current working directory at the time of the operation.
fn absolute(raw: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for comp in std::path::absolute(raw).ok()?.components() {
        match comp {
            Component::CurDir => {},
            Component::ParentDir => {
                path.pop();
            },
            other => path.push(other.as_os_str()),
        }
    }
    Some(path)
}

// Resolve the existing part of a startup grant once. A directory may be
// created later, and system paths such as /tmp are themselves symlinks.
fn resolved_location(path: &std::path::Path) -> Option<PathBuf> {
    let mut ancestor = path;
    loop {
        if let Ok(real) = ancestor.canonicalize() {
            return Some(real.join(path.strip_prefix(ancestor).ok()?));
        }
        ancestor = ancestor.parent()?;
    }
}

impl Grant {
    fn resolved(&self) -> Option<Self> {
        match self {
            Self::All => Some(Self::All),
            Self::Directory(path) => resolved_location(path).map(Self::Directory),
            Self::Exact(path) => resolved_location(path).map(Self::Exact),
            Self::Prefix(prefix) => {
                let path = std::path::Path::new(prefix);
                let real = resolved_location(path.parent()?)?.join(path.file_name()?);
                Some(Self::Prefix(real.to_str()?.to_owned()))
            },
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        if raw == "*" {
            return Some(Self::All);
        }
        if let Some((prefix, _)) = raw.split_once('*') {
            // A wildcard consumes the rest of the pattern. Preserve the
            // component boundary in "dir/*" but allow "file*" to match "files".
            if prefix.is_empty() || prefix.ends_with(std::path::is_separator) {
                return absolute(if prefix.is_empty() { "." } else { prefix }).map(Self::Directory);
            }
            return Some(Self::Prefix(absolute(prefix)?.to_str()?.to_owned()));
        }
        let path = absolute(raw)?;
        Some(if path.is_dir() {
            Self::Directory(path)
        } else {
            Self::Exact(path)
        })
    }
}

pub fn init(cfg: PermissionConfig) {
    let mut read: Vec<_> = cfg.fs_read.iter().filter_map(|p| Grant::parse(p)).collect();
    // An explicitly supplied script or preload grants only the file itself.
    // Neither directories nor '*' in its name can introduce a pattern.
    read.extend(cfg.entry_files.iter().filter_map(|file| {
        let path = absolute(file)?;
        path.is_file().then_some(Grant::Exact(path))
    }));
    let _ = CONFIG.set(Permissions {
        read_targets: read.iter().filter_map(Grant::resolved).collect(),
        read,
        write: cfg
            .fs_write
            .iter()
            .filter_map(|p| Grant::parse(p))
            .collect(),
        child: cfg.allow_child,
        worker: cfg.allow_worker,
        addon: cfg.allow_addon,
        wasi: cfg.allow_wasi,
    });
}

#[inline]
pub fn is_enabled() -> bool {
    CONFIG.get().is_some()
}

fn matches_fs_list(patterns: &[Grant], reference: Option<&str>) -> bool {
    if patterns.iter().any(|p| matches!(p, Grant::All)) {
        return true;
    }
    let Some(target) = reference.and_then(absolute) else {
        return false;
    };
    matches_path(patterns, &target)
}

fn matches_path(patterns: &[Grant], target: &std::path::Path) -> bool {
    patterns.iter().any(|grant| match grant {
        Grant::All => true,
        Grant::Exact(path) => target == path,
        Grant::Directory(path) => target.starts_with(path),
        Grant::Prefix(prefix) => target.to_str().is_some_and(|s| s.starts_with(prefix)),
    })
}

pub fn has(scope: &str, reference: Option<&str>) -> bool {
    let Some(cfg) = CONFIG.get() else {
        return true;
    };
    match scope {
        "fs" => matches_fs_list(&cfg.read, None) && matches_fs_list(&cfg.write, None),
        "fs.read" => matches_fs_list(&cfg.read, reference),
        "fs.write" => matches_fs_list(&cfg.write, reference),
        "child" => cfg.child,
        "worker" => cfg.worker,
        "addon" => cfg.addon,
        "wasi" => cfg.wasi,
        _ => false,
    }
}

fn denied<'js>(
    ctx: &Ctx<'js>,
    scope: &str,
    reference: Option<&str>,
) -> rquickjs::Result<Exception<'js>> {
    let flag = match scope {
        "FileSystemRead" => "--allow-fs-read",
        "FileSystemWrite" => "--allow-fs-write",
        "ChildProcess" => "--allow-child-process",
        "WorkerThreads" => "--allow-worker",
        "Addon" => "--allow-addons",
        "WASI" => "--allow-wasi",
        _ => "",
    };
    let mut msg = "Access to this API has been restricted.".to_string();
    if !flag.is_empty() {
        msg.push_str(&format!(" Use {flag} to manage permissions."));
    }
    let ex = Exception::from_message(ctx.clone(), &msg)?;
    let obj = ex.as_object();
    obj.set("code", "ERR_ACCESS_DENIED")?;
    obj.set("permission", scope)?;
    if let Some(r) = reference {
        obj.set("resource", r)?;
    }
    Ok(ex)
}

pub fn deny_error(ctx: &Ctx<'_>, scope: &str, reference: Option<&str>) -> Error {
    match denied(ctx, scope, reference) {
        Ok(ex) => ex.throw(),
        Err(err) => err,
    }
}

pub fn read_denial<'js>(ctx: &Ctx<'js>, path: &str) -> rquickjs::Result<Option<Exception<'js>>> {
    if has("fs.read", Some(path)) {
        Ok(None)
    } else {
        denied(ctx, "FileSystemRead", Some(path)).map(Some)
    }
}

#[inline]
pub fn ensure_fs_read(ctx: &Ctx<'_>, path: &str) -> Result<(), Error> {
    if is_enabled() && !has("fs.read", Some(path)) {
        return Err(deny_error(ctx, "FileSystemRead", Some(path)));
    }
    Ok(())
}

/// Check the canonical target as well as the original path before a local
/// URL read. Only report the user-supplied path on denial.
pub fn ensure_read_target(
    ctx: &Ctx<'_>,
    original: &str,
    target: &std::path::Path,
) -> Result<(), Error> {
    if CONFIG
        .get()
        .is_some_and(|cfg| !matches_path(&cfg.read_targets, target))
    {
        return Err(deny_error(ctx, "FileSystemRead", Some(original)));
    }
    Ok(())
}

#[inline]
pub fn ensure_fs_write(ctx: &Ctx<'_>, path: &str) -> Result<(), Error> {
    if is_enabled() && !has("fs.write", Some(path)) {
        return Err(deny_error(ctx, "FileSystemWrite", Some(path)));
    }
    Ok(())
}

#[inline]
pub fn ensure_worker(ctx: &Ctx<'_>) -> Result<(), Error> {
    if !has("worker", None) {
        return Err(deny_error(ctx, "WorkerThreads", None));
    }
    Ok(())
}

#[inline]
pub fn ensure_child_process(ctx: &Ctx<'_>, command: &str) -> Result<(), Error> {
    if is_enabled() && !has("child", None) {
        return Err(deny_error(ctx, "ChildProcess", Some(command)));
    }
    Ok(())
}

#[inline]
pub fn ensure_addon(ctx: &Ctx<'_>) -> Result<(), Error> {
    if is_enabled() && !has("addon", None) {
        return Err(deny_error(ctx, "Addon", None));
    }
    Ok(())
}
