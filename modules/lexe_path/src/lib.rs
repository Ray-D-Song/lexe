// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
mod flavor;
mod glob;
pub use glob::{expand_braces, matches_glob};

use flavor::{split_ext, Flavor, HOST};
use lexe_utils::error::invalid_arg;

use std::{
    borrow::Cow,
    path::{Component, Path, PathBuf, MAIN_SEPARATOR, MAIN_SEPARATOR_STR},
};

use lexe_utils::module::ModuleInfo;
use rquickjs::{
    function::Opt,
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Rest},
    Ctx, IntoJs, Object, Result, Value,
};

pub struct PathModule;

#[cfg(windows)]
pub const CURRENT_DIR_STR: &str = ".\\";

#[cfg(windows)]
const FORWARD_SLASH_STR: &str = "/";

#[cfg(not(windows))]
pub const CURRENT_DIR_STR: &str = "./";

#[cfg(windows)]
use memchr::{memchr, memchr2, memchr2_iter};

#[cfg(windows)]
pub fn replace_backslash(path: impl Into<String>) -> String {
    let mut path = path.into();
    let bytes = unsafe { path.as_bytes_mut() };

    let mut start = 0;
    while let Some(pos) = memchr(b'\\', &bytes[start..]) {
        bytes[start + pos] = b'/';
        start += pos + 1;
    }
    path
}

#[cfg(not(windows))]
pub fn replace_backslash(path: impl Into<String>) -> String {
    path.into().replace('\\', "/")
}

#[cfg(windows)]
fn find_next_separator(s: &str) -> Option<usize> {
    memchr2(b'\\', b'/', s.as_bytes())
}

#[cfg(not(windows))]
fn find_next_separator(s: &str) -> Option<usize> {
    s.find(MAIN_SEPARATOR)
}

#[cfg(windows)]
fn find_last_sep(path: &str) -> Option<usize> {
    memchr2_iter(b'\\', b'/', path.as_bytes()).next_back()
}

#[cfg(not(windows))]
fn find_last_sep(path: &str) -> Option<usize> {
    path.rfind(MAIN_SEPARATOR)
}

pub fn dirname<'a, P: Into<Cow<'a, str>>>(path: P) -> String {
    HOST.dirname(&path.into()).into()
}

pub fn name_extname(path: &str) -> (&str, &str) {
    split_ext(HOST.basename(path, None))
}

pub fn basename(path: String, suffix: Opt<String>) -> String {
    HOST.basename(&path, suffix.0.as_deref()).into()
}

pub fn join_path<S, I>(parts: I) -> String
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
{
    join_path_with_separator(parts, false)
}

pub fn join_path_with_separator<S, I>(parts: I, force_posix_sep: bool) -> String
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
{
    //fine because we're either moving or storing references
    let parts_vec: Vec<S> = parts.into_iter().collect();
    //add one slash plus drive letter
    //max is probably parts+size
    let likely_max_size = parts_vec
        .iter()
        .map(|p| p.as_ref().len() + 1)
        .sum::<usize>()
        + 10;
    let result = String::with_capacity(likely_max_size);
    join_resolve_path(parts_vec, false, result, PathBuf::new(), force_posix_sep)
}

pub fn resolve_path<S, I>(parts: I) -> Result<String>
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
{
    resolve_path_with_separator(parts, false)
}

pub fn resolve_path_with_separator<S, I>(parts: I, force_posix_sep: bool) -> Result<String>
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
{
    // An absolute path does not depend on a still accessible working
    // directory. In particular a preload can require its siblings after
    // the parent shell has removed cwd.
    let mut parts = parts.into_iter().peekable();
    #[cfg(unix)]
    let cwd = if parts.peek().is_some_and(|p| p.as_ref().starts_with('/')) {
        PathBuf::from("/")
    } else {
        std::env::current_dir()?
    };
    #[cfg(not(unix))]
    let cwd = std::env::current_dir()?;

    let mut result = cwd.clone().into_os_string().into_string().unwrap();
    //add MAIN_SEPARATOR if we're not on already MAIN_SEPARATOR
    if !result.ends_with(MAIN_SEPARATOR) {
        result.push(MAIN_SEPARATOR);
    }
    #[cfg(windows)]
    {
        if force_posix_sep {
            result = result.replace(MAIN_SEPARATOR, FORWARD_SLASH_STR);
        }
    }
    Ok(join_resolve_path(parts, true, result, cwd, force_posix_sep))
}

pub fn relative<F, T>(from: F, to: T) -> Result<String>
where
    F: AsRef<str>,
    T: AsRef<str>,
{
    let from_ref = from.as_ref();
    let to_ref = to.as_ref();
    if from_ref == to_ref {
        return Ok("".into());
    }

    let mut abs_from = None;

    if !is_absolute(from_ref) {
        abs_from = Some(
            std::env::current_dir()?.to_string_lossy().to_string() + MAIN_SEPARATOR_STR + from_ref,
        );
    }

    let mut abs_to = None;

    if !is_absolute(to_ref) {
        abs_to = Some(
            std::env::current_dir()?.to_string_lossy().to_string() + MAIN_SEPARATOR_STR + to_ref,
        );
    }

    let from_ref = abs_from.as_deref().unwrap_or(from_ref);
    let to_ref = abs_to.as_deref().unwrap_or(to_ref);

    let mut from_index = 0;
    let mut to_index = 0;
    // skip common prefix
    while from_index < from_ref.len() && to_index < to_ref.len() {
        let from_next = find_next_separator(&from_ref[from_index..])
            .unwrap_or(from_ref.len() - from_index)
            + from_index;
        let to_next =
            find_next_separator(&to_ref[to_index..]).unwrap_or(to_ref.len() - to_index) + to_index;
        if from_ref[from_index..from_next] != to_ref[to_index..to_next] {
            break;
        }
        from_index = from_next + 1; //move past the separator
        to_index = to_next + 1; //move past the separator
    }
    let mut relative = String::new();
    // add ".." for each remaining component in 'from'
    while from_index < from_ref.len() {
        let from_next = find_next_separator(&from_ref[from_index..])
            .unwrap_or(from_ref.len() - from_index)
            + from_index;
        if !relative.is_empty() {
            relative.push(MAIN_SEPARATOR);
        }
        relative.push_str("..");
        from_index = from_next + 1; // Move past the separator
    }
    // add the remaining components from 'to'
    while to_index < to_ref.len() {
        let to_next =
            find_next_separator(&to_ref[to_index..]).unwrap_or(to_ref.len() - to_index) + to_index;
        if !relative.is_empty() {
            relative.push(MAIN_SEPARATOR);
        }
        let component = &to_ref[to_index..to_next];
        if component != "." {
            relative.push_str(component);
        }
        to_index = to_next + 1; // Move past the separator
    }
    Ok(if relative.is_empty() {
        ".".into()
    } else {
        relative
    })
}

fn join_resolve_path<S, I>(
    parts: I,
    resolve: bool,
    mut result: String,
    cwd: PathBuf,
    force_posix_sep: bool,
) -> String
where
    S: AsRef<str>,
    I: IntoIterator<Item = S>,
{
    let (sep, sep_str) = if force_posix_sep {
        ('/', "/")
    } else {
        (MAIN_SEPARATOR, MAIN_SEPARATOR_STR)
    };

    let mut resolve_cow: Cow<str>;
    let mut empty = true;
    let mut prefix_len = 0;

    let mut index_stack = Vec::with_capacity(16);

    // Remove the trailing sep: /a/b// -> /a/b
    if ends_with_sep(&result) && result.len() > 1 {
        result.truncate(result.len() - 1);
    }

    for part in parts {
        let mut part_ref: &str = part.as_ref();
        let mut start = 0;
        if resolve {
            if cfg!(not(windows)) {
                if part_ref.starts_with(MAIN_SEPARATOR) {
                    empty = false;
                    result = MAIN_SEPARATOR.into();
                    index_stack.clear();
                    start = 1;
                }
            } else {
                let starts_with_sep = starts_with_sep(part_ref);
                if starts_with_sep {
                    let (prefix, _) = get_path_prefix(&cwd);
                    prefix_len = prefix.len();
                    result = prefix;
                    index_stack.clear();
                    empty = false;
                    result.push(sep);
                } else {
                    let path_buf: PathBuf = PathBuf::from(part_ref);
                    if path_buf.is_absolute() {
                        empty = false;
                        let (prefix, mut components) = get_path_prefix(&path_buf);
                        if !prefix.is_empty() {
                            components.next(); //consume prefix
                        }
                        prefix_len = prefix.len();
                        result = prefix;
                        index_stack.clear();
                        result.push(sep);
                        resolve_cow = components
                            .map(|comp| comp.as_os_str().to_str().unwrap_or_default()) // Convert each component to &str
                            .collect::<Vec<&str>>() // Collect into a vector of &str
                            .join(sep_str)
                            .into();
                        part_ref = resolve_cow.as_ref();
                    }
                }
            }
        } else if starts_with_sep(part_ref) && empty {
            empty = false;
            result.push(sep);
            start = 1;
        }

        while start < part_ref.len() {
            let end = find_next_separator(&part_ref[start..]).map_or(part_ref.len(), |i| i + start);
            match &part_ref[start..end] {
                ".." => {
                    if let Some(last_index) = index_stack.pop() {
                        result.truncate(last_index);
                    } else if empty {
                        if let Some(last_index) = find_last_sep(&result) {
                            // Resolving through the cwd must retain the filesystem root.
                            result.truncate(if resolve {
                                last_index.max(prefix_len + 1)
                            } else {
                                last_index
                            });
                        }
                    }
                },
                "" | "." => {
                    //ignore
                },
                sub_part => {
                    let len = result.len();
                    if !result.ends_with(sep) && !result.is_empty() {
                        result.push(sep);
                    }
                    result.push_str(sub_part);
                    result.push(sep);
                    index_stack.push(len);
                },
            }
            start = end + 1;
        }
    }

    if result.len() > prefix_len + 1 && ends_with_sep(&result) {
        result.truncate(result.len() - 1);
    }

    result
}

pub fn resolve(path: Rest<String>) -> Result<String> {
    resolve_path(path.iter())
}

fn get_path_prefix(cwd: &Path) -> (String, std::iter::Peekable<std::path::Components<'_>>) {
    let mut components = cwd.components().peekable();

    let prefix = if let Some(Component::Prefix(prefix)) = components.peek() {
        prefix.as_os_str().to_str().unwrap().to_string()
    } else {
        "".into()
    };

    (prefix, components)
}

pub fn normalize<P: AsRef<str>>(path: P) -> String {
    join_path([path].iter())
}

#[allow(dead_code)] //used by windows
fn starts_with_sep(path: &str) -> bool {
    matches!(path.as_bytes().first().unwrap_or(&0), b'/' | b'\\')
}

#[cfg(windows)]
pub fn ends_with_sep(path: &str) -> bool {
    matches!(path.as_bytes().last().unwrap_or(&0), b'/' | b'\\')
}

#[cfg(not(windows))]
pub fn ends_with_sep(path: &str) -> bool {
    path.ends_with(MAIN_SEPARATOR)
}

#[cfg(windows)]
pub fn is_absolute(path: &str) -> bool {
    starts_with_sep(path) || PathBuf::from(path).is_absolute()
}

#[cfg(not(windows))]
pub fn is_absolute(path: &str) -> bool {
    path.starts_with(MAIN_SEPARATOR)
}

fn cwd(ctx: &Ctx<'_>) -> Result<String> {
    if let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? {
        let cwd = process.get::<_, rquickjs::Function>("cwd")?;
        return cwd.call((rquickjs::function::This(process),));
    }
    Ok(std::env::current_dir()?.to_string_lossy().into_owned())
}

/// Resolve a file URL's explicit platform flavor using the same rules as node:path.
pub fn resolve_for_platform(ctx: &Ctx<'_>, path: String, windows: bool) -> Result<String> {
    let flavor = if windows {
        Flavor::Win32
    } else {
        Flavor::Posix
    };
    flavor.resolve(&[path], || cwd(ctx))
}

fn to_namespaced_path<'js>(
    ctx: Ctx<'js>,
    flavor: Flavor,
    path: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let path = path.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let Some(s_val) = path.as_string() else {
        return Ok(path);
    };
    if flavor == Flavor::Posix {
        return Ok(path);
    }
    let s = s_val.to_string()?;
    if s.is_empty() {
        return Ok(path);
    }
    let resolved = flavor.resolve(&[s], || cwd(&ctx))?;
    if resolved.len() <= 2 {
        return Ok(path);
    }
    let out = if let Some(unc) = resolved.strip_prefix("\\\\") {
        if unc.starts_with(['?', '.']) {
            resolved
        } else {
            format!("\\\\?\\UNC\\{unc}")
        }
    } else if resolved.as_bytes().get(1..3) == Some(b":\\") {
        format!("\\\\?\\{resolved}")
    } else {
        resolved
    };
    out.into_js(&ctx)
}

fn string_arg(ctx: &Ctx<'_>, name: &str, arg: Opt<Value<'_>>) -> Result<String> {
    arg.0
        .as_ref()
        .and_then(Value::as_string)
        .ok_or_else(|| invalid_arg(ctx, name, "string", arg.0.as_ref()))?
        .to_string()
}

fn paths(ctx: &Ctx<'_>, parts: Rest<Value<'_>>) -> Result<Vec<String>> {
    parts
        .0
        .iter()
        .enumerate()
        .map(|(i, part)| {
            part.as_string()
                .ok_or_else(|| invalid_arg(ctx, &format!("paths[{i}]"), "string", Some(part)))?
                .to_string()
        })
        .collect()
}

fn format_path(ctx: Ctx<'_>, flavor: Flavor, arg: Opt<Value<'_>>) -> Result<String> {
    let obj = arg
        .0
        .as_ref()
        .and_then(Value::as_object)
        .filter(|o| !o.is_array() && !o.is_function())
        .ok_or_else(|| invalid_arg(&ctx, "pathObject", "object", arg.0.as_ref()))?;
    let field = |name: &str| -> Result<String> {
        Ok(obj
            .get::<_, Option<rquickjs::Coerced<String>>>(name)?
            .map(|v| v.0)
            .unwrap_or_default())
    };
    let mut dir = field("dir")?;
    let root = field("root")?;
    if dir.is_empty() {
        dir = root.clone();
    }
    let mut base = field("base")?;
    if base.is_empty() {
        base = field("name")?;
        let ext = field("ext")?;
        if !ext.is_empty() && !ext.starts_with('.') {
            base.push('.');
        }
        base.push_str(&ext);
    }
    if dir.is_empty() {
        return Ok(base);
    }
    if dir != root {
        dir.push_str(flavor.sep());
    }
    dir.push_str(&base);
    Ok(dir)
}

fn declare_path_exports(declare: &Declarations) -> Result<()> {
    declare.declare("basename")?;
    declare.declare("dirname")?;
    declare.declare("extname")?;
    declare.declare("format")?;
    declare.declare("parse")?;
    declare.declare("join")?;
    declare.declare("resolve")?;
    declare.declare("relative")?;
    declare.declare("normalize")?;
    declare.declare("isAbsolute")?;
    declare.declare("toNamespacedPath")?;
    declare.declare("_makeLong")?;
    declare.declare("matchesGlob")?;
    declare.declare("delimiter")?;
    declare.declare("sep")?;
    declare.declare("posix")?;
    declare.declare("win32")?;
    declare.declare("default")?;
    Ok(())
}

fn build_flavor<'js>(ctx: &Ctx<'js>, flavor: Flavor) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set(
        "dirname",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
            Ok::<String, rquickjs::Error>(
                flavor.dirname(&string_arg(&ctx, "path", path)?).to_owned(),
            )
        }),
    )?;
    obj.set(
        "basename",
        Func::from(
            move |ctx: Ctx<'js>, path: Opt<Value<'js>>, suffix: Opt<Value<'js>>| {
                let path = string_arg(&ctx, "path", path)?;
                let suffix = suffix
                    .0
                    .filter(|v| !v.is_undefined())
                    .map(|v| string_arg(&ctx, "suffix", Opt(Some(v))))
                    .transpose()?;
                Ok::<String, rquickjs::Error>(flavor.basename(&path, suffix.as_deref()).into())
            },
        ),
    )?;
    obj.set(
        "extname",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
            let path = string_arg(&ctx, "path", path)?;
            Ok::<String, rquickjs::Error>(split_ext(flavor.basename(&path, None)).1.into())
        }),
    )?;
    obj.set(
        "parse",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
            let path = string_arg(&ctx, "path", path)?;
            let (root, dir, base) = flavor.parse(&path);
            let (name, ext) = split_ext(base);
            let result = Object::new(ctx)?;
            result.set("root", root)?;
            result.set("dir", dir)?;
            result.set("base", base)?;
            result.set("ext", ext)?;
            result.set("name", name)?;
            Ok::<_, rquickjs::Error>(result)
        }),
    )?;
    obj.set(
        "format",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| format_path(ctx, flavor, path)),
    )?;
    obj.set(
        "join",
        Func::from(move |ctx: Ctx<'js>, parts: Rest<Value<'js>>| {
            Ok::<_, rquickjs::Error>(flavor.join(&paths(&ctx, parts)?))
        }),
    )?;
    obj.set(
        "resolve",
        Func::from(move |ctx: Ctx<'js>, parts: Rest<Value<'js>>| {
            flavor.resolve(&paths(&ctx, parts)?, || cwd(&ctx))
        }),
    )?;
    obj.set(
        "relative",
        Func::from(
            move |ctx: Ctx<'js>, from: Opt<Value<'js>>, to: Opt<Value<'js>>| {
                flavor.relative(
                    string_arg(&ctx, "from", from)?,
                    string_arg(&ctx, "to", to)?,
                    || cwd(&ctx),
                )
            },
        ),
    )?;
    obj.set(
        "normalize",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
            Ok::<_, rquickjs::Error>(flavor.normalize(&string_arg(&ctx, "path", path)?))
        }),
    )?;
    obj.set(
        "isAbsolute",
        Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
            Ok::<_, rquickjs::Error>(flavor.absolute(&string_arg(&ctx, "path", path)?))
        }),
    )?;
    let ns = Func::from(move |ctx: Ctx<'js>, path: Opt<Value<'js>>| {
        to_namespaced_path(ctx, flavor, path)
    })
    .into_js(ctx)?;
    obj.set("toNamespacedPath", ns.clone())?;
    obj.set("_makeLong", ns)?;
    obj.set(
        "matchesGlob",
        Func::from(
            move |ctx: Ctx<'js>, path: Opt<Value<'js>>, pattern: Opt<Value<'js>>| {
                Ok::<_, rquickjs::Error>(glob::matches_glob(
                    &string_arg(&ctx, "path", path)?,
                    &string_arg(&ctx, "pattern", pattern)?,
                    flavor == Flavor::Win32,
                ))
            },
        ),
    )?;
    obj.prop("delimiter", if flavor == Flavor::Win32 { ";" } else { ":" })?;
    obj.prop("sep", flavor.sep())?;
    Ok(obj)
}

#[derive(rquickjs::JsLifetime)]
struct PathObjects<'js>(Object<'js>, Object<'js>);

fn build_posix_and_win32<'js>(ctx: &Ctx<'js>) -> Result<(Object<'js>, Object<'js>)> {
    if let Some(pair) = ctx.userdata::<PathObjects>() {
        return Ok((pair.0.clone(), pair.1.clone()));
    }
    let posix = build_flavor(ctx, Flavor::Posix)?;
    let win32 = build_flavor(ctx, Flavor::Win32)?;
    // Cross-link like Node: path.posix.win32 === path.win32, etc.
    posix.set("posix", posix.clone())?;
    posix.set("win32", win32.clone())?;
    win32.set("posix", posix.clone())?;
    win32.set("win32", win32.clone())?;

    let _ = ctx.store_userdata(PathObjects(posix.clone(), win32.clone()));
    Ok((posix, win32))
}

fn export_path_object<'js>(exports: &Exports<'js>, obj: Object<'js>) -> Result<()> {
    for key in [
        "basename",
        "dirname",
        "extname",
        "format",
        "parse",
        "join",
        "resolve",
        "relative",
        "normalize",
        "isAbsolute",
        "toNamespacedPath",
        "_makeLong",
        "matchesGlob",
        "delimiter",
        "sep",
        "posix",
        "win32",
    ] {
        let val: Value = obj.get(key)?;
        exports.export(key, val)?;
    }
    exports.export("default", obj)?;
    Ok(())
}

impl ModuleDef for PathModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare_path_exports(declare)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let (posix, win32) = build_posix_and_win32(ctx)?;
        export_path_object(exports, if cfg!(windows) { win32 } else { posix })
    }
}

pub struct PathPosixModule;

impl ModuleDef for PathPosixModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare_path_exports(declare)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let (posix, _) = build_posix_and_win32(ctx)?;
        export_path_object(exports, posix)
    }
}

impl From<PathPosixModule> for ModuleInfo<PathPosixModule> {
    fn from(val: PathPosixModule) -> Self {
        ModuleInfo {
            name: "path/posix",
            module: val,
        }
    }
}

pub struct PathWin32Module;

impl ModuleDef for PathWin32Module {
    fn declare(declare: &Declarations) -> Result<()> {
        declare_path_exports(declare)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let (_, win32) = build_posix_and_win32(ctx)?;
        export_path_object(exports, win32)
    }
}

impl From<PathWin32Module> for ModuleInfo<PathWin32Module> {
    fn from(val: PathWin32Module) -> Self {
        ModuleInfo {
            name: "path/win32",
            module: val,
        }
    }
}

impl From<PathModule> for ModuleInfo<PathModule> {
    fn from(val: PathModule) -> Self {
        ModuleInfo {
            name: "path",
            module: val,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{env::set_current_dir, sync::Mutex};

    static THREAD_LOCK: Lazy<Mutex<()>> = Lazy::new(Mutex::default);

    use once_cell::sync::Lazy;

    use super::*;

    #[test]
    fn test_relative() {
        let _shared = THREAD_LOCK.lock().unwrap();
        let cwd = std::env::current_dir().expect("unable to get current working directory");
        set_current_dir("/").expect("unable to set working directory to /");

        assert_eq!(
            relative("a/b/c", "b/c").unwrap(),
            "../../../b/c".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            relative("/data/orandea/test/aaa", "/data/orandea/impl/bbb").unwrap(),
            "../../impl/bbb".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            relative("/a/b/c", "/a/d").unwrap(),
            "../../d".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(relative("/a/b/c", "/a/b/c/d").unwrap(), "d");
        assert_eq!(relative("/a/b/c", "/a/b/c").unwrap(), "");

        assert_eq!(
            relative("a/b", "a/b/c/d").unwrap(),
            "c/d".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            relative("a/b/c", "b/c").unwrap(),
            "../../../b/c".replace('/', MAIN_SEPARATOR_STR)
        );

        set_current_dir(cwd).expect("unable to set working directory back");
    }

    #[test]
    fn test_dirname() {
        assert_eq!(dirname("/usr/local/bin".to_string()), "/usr/local");
        assert_eq!(dirname("/usr/local/".to_string()), "/usr");
        assert_eq!(dirname("usr/local/bin".to_string()), "usr/local");
        assert_eq!(dirname("/".to_string()), "/");
        assert_eq!(dirname("".to_string()), ".");
    }

    #[test]
    fn test_basename() {
        assert_eq!(basename("/usr/local/bin".to_string(), Opt(None)), "bin");
        assert_eq!(
            basename("/usr/local/bin.txt".to_string(), Opt(None)),
            "bin.txt"
        );
        assert_eq!(
            basename(
                "/usr/local/bin.txt".to_string(),
                Opt(Some(".txt".to_string()))
            ),
            "bin"
        );
        assert_eq!(basename("".to_string(), Opt(None)), "");
        assert_eq!(basename("/".to_string(), Opt(None)), "");
    }

    #[test]
    fn test_extname() {
        assert_eq!(name_extname("/usr/local/bin.txt").1, ".txt");
        assert_eq!(name_extname("/usr/local/bin").1, "");
        assert_eq!(name_extname("file.tar.gz").1, ".gz");
        assert_eq!(name_extname(".bashrc").1, "");
        assert_eq!(name_extname("").1, "");
    }

    #[test]
    fn test_join() {
        // Standard cases
        assert_eq!(
            join_path(["/usr", "local", "bin"].iter()),
            "/usr/local/bin".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            join_path(["/usr", "/local", "bin"].iter()),
            "/usr/local/bin".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            join_path(["usr", "local", "bin"].iter()),
            "usr/local/bin".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(join_path(["", "bin"].iter()), "bin");

        // Complex cases
        assert_eq!(
            join_path(["/usr", "..", "local", "bin"].iter()),
            "/local/bin".replace('/', MAIN_SEPARATOR_STR)
        ); // Parent dir
        assert_eq!(
            join_path([".", "usr", "local"]),
            "usr/local".replace('/', MAIN_SEPARATOR_STR)
        ); // Current dir
        assert_eq!(
            join_path(["/usr", ".", "bin"].iter()),
            "/usr/bin".replace('/', MAIN_SEPARATOR_STR)
        ); // Current dir in middle
        assert_eq!(
            join_path(["usr", "local", "bin", ".."].iter()),
            "usr/local".replace('/', MAIN_SEPARATOR_STR)
        ); // Ending with parent dir
        assert_eq!(
            join_path(["/usr", "local", "", "bin"].iter()),
            "/usr/local/bin".replace('/', MAIN_SEPARATOR_STR)
        ); // Empty component in path
        assert_eq!(
            join_path(["/usr", "local", ".hidden"].iter()),
            "/usr/local/.hidden".replace('/', MAIN_SEPARATOR_STR)
        ); // Hidden file
    }

    #[test]
    fn test_resolve_path() {
        let _shared = THREAD_LOCK.lock().unwrap();
        let prefix = if cfg!(windows) {
            if let Some(Component::Prefix(prefix)) =
                std::env::current_dir().unwrap().components().next()
            {
                prefix.as_os_str().to_str().unwrap().to_string()
            } else {
                "".into()
            }
        } else {
            "".into()
        };

        assert_eq!(
            resolve_path(["", "foo/bar"].iter()).unwrap(),
            std::env::current_dir()
                .unwrap()
                .join("foo/bar".replace('/', MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .to_string()
        );

        // Standard cases
        assert_eq!(
            resolve_path(["/"].iter()).unwrap(),
            prefix.clone() + MAIN_SEPARATOR_STR
        );

        // Standard cases
        assert_eq!(
            resolve_path(["/foo/bar", "../baz"].iter()).unwrap(),
            prefix.clone() + &"/foo/baz".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            resolve_path(["/foo/bar", "./baz"].iter()).unwrap(),
            prefix.clone() + &"/foo/bar/baz".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            resolve_path(["foo/bar", "/baz"].iter()).unwrap(),
            prefix.clone() + &"/baz".replace('/', MAIN_SEPARATOR_STR)
        );

        // Complex cases
        assert_eq!(
            resolve_path(["/foo", "bar", ".", "baz"].iter()).unwrap(),
            prefix.clone() + &"/foo/bar/baz".replace('/', MAIN_SEPARATOR_STR)
        ); // Current dir in middle
        assert_eq!(
            resolve_path(["/foo", "bar", "..", "baz"].iter()).unwrap(),
            prefix.clone() + &"/foo/baz".replace('/', MAIN_SEPARATOR_STR)
        ); // Parent dir in middle
        assert_eq!(
            resolve_path(["/foo", "bar", "../..", "baz"].iter()).unwrap(),
            prefix.clone() + &"/baz".replace('/', MAIN_SEPARATOR_STR)
        ); // Double parent dir
        assert_eq!(
            resolve_path(["/foo", "bar", ".hidden"].iter()).unwrap(),
            prefix.clone() + &"/foo/bar/.hidden".replace('/', MAIN_SEPARATOR_STR)
        ); // Hidden file
        assert_eq!(
            resolve_path(["/foo", ".", "bar", "."].iter()).unwrap(),
            prefix.clone() + &"/foo/bar".replace('/', MAIN_SEPARATOR_STR)
        ); // Multiple current dirs
        assert_eq!(
            resolve_path(["/foo", "..", "..", "bar"].iter()).unwrap(),
            prefix.clone() + &"/bar".replace('/', MAIN_SEPARATOR_STR)
        ); // Multiple parent dirs
        assert_eq!(
            resolve_path(["/foo/bar", "/..", "baz"].iter()).unwrap(),
            prefix.clone() + &"/baz".replace('/', MAIN_SEPARATOR_STR)
        ); // Parent dir with absolute path

        assert_eq!(
            resolve_path(["../foo"].iter()).unwrap(),
            std::env::current_dir()
                .unwrap()
                .parent()
                .unwrap()
                .join("foo".replace('/', MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .to_string()
        ); // Start with ..

        assert_eq!(
            resolve_path(["../".repeat(32)].iter()).unwrap(),
            prefix + MAIN_SEPARATOR_STR
        ); // Traversal above the root stays at the root.
    }

    #[test]
    fn test_normalize() {
        assert_eq!(
            normalize("/foo//bar//baz"),
            "/foo/bar/baz".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            normalize("/foo/./bar/../baz"),
            "/foo/baz".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(
            normalize("foo/bar/"),
            "foo/bar".replace('/', MAIN_SEPARATOR_STR)
        );
        assert_eq!(normalize("./foo"), "foo");
    }

    #[test]
    fn test_is_absolute() {
        assert!(is_absolute("/usr/local/bin"));
        assert!(!is_absolute("usr/local/bin"));
        #[cfg(windows)]
        assert!(is_absolute("C:\\Program Files")); // for Windows systems
        assert!(!is_absolute("./local/bin"));
    }

    #[test]
    fn test_replace_backslash() {
        assert_eq!(replace_backslash("C:\\Program Files"), "C:/Program Files");
        assert_eq!(replace_backslash("/usr/local/bin"), "/usr/local/bin");
        assert_eq!(replace_backslash("C:\\Users\\User\\"), "C:/Users/User/");
    }
}
