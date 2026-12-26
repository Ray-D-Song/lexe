// SPDX-License-Identifier: Apache-2.0
use super::{path_from_value, Dirent};
use rquickjs::{
    atom::PredefinedAtom, function::Opt, Array, Class, Ctx, Exception, Function, IntoJs, Result,
    Value,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Component, Path, PathBuf},
};

/// `fs.promises.glob(pattern[, options])` — an async iterator over matches.
pub(super) fn glob_entries<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    Function::new(
        ctx.clone(),
        |ctx: Ctx<'js>, pattern: Value<'js>, options: Opt<Value<'js>>| -> Result<Value<'js>> {
            glob_run(&ctx, pattern, options)
        },
    )
}

fn parse_glob_patterns<'js>(ctx: &Ctx<'js>, pattern: Value<'js>) -> Result<Vec<String>> {
    if let Some(s) = pattern.as_string() {
        return Ok(vec![s.to_string()?]);
    }
    if let Some(arr) = pattern.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr.iter::<String>() {
            out.push(item?);
        }
        return Ok(out);
    }
    Err(Exception::throw_type(
        ctx,
        "The \"pattern\" argument must be a string or string[]",
    ))
}

enum GlobExclude<'js> {
    None,
    Patterns(Vec<String>),
    Func(Function<'js>),
}

fn glob_collect<'js>(
    ctx: &Ctx<'js>,
    pattern: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Array<'js>> {
    let patterns = parse_glob_patterns(ctx, pattern)?;
    let mut cwd_explicit = false;
    let mut cwd = None;
    let mut with_file_types = false;
    let mut exclude = GlobExclude::None;

    if let Some(opts) = options.0.as_ref().and_then(|v| v.as_object()) {
        if let Some(cwd_val) = opts.get::<_, Option<Value>>("cwd")? {
            if !cwd_val.is_null() && !cwd_val.is_undefined() {
                cwd = Some(path_from_value(ctx, cwd_val)?);
                cwd_explicit = true;
            }
        }
        if let Some(wft) = opts.get::<_, Option<bool>>("withFileTypes")? {
            with_file_types = wft;
        }
        if let Some(excl) = opts.get::<_, Option<Value>>("exclude")? {
            if let Some(f) = excl.as_function() {
                exclude = GlobExclude::Func(f.clone());
            } else if let Some(arr) = excl.as_array() {
                let mut matchers = Vec::with_capacity(arr.len());
                for item in arr.iter::<String>() {
                    matchers.extend(
                        lexe_path::expand_braces(&item?)
                            .into_iter()
                            .map(|p| normalize_exclude(&p)),
                    );
                }
                exclude = GlobExclude::Patterns(matchers);
            } else if !excl.is_null() && !excl.is_undefined() {
                return Err(Exception::throw_type(
                    ctx,
                    "The \"options.exclude\" property must be a function or string[]",
                ));
            }
        }
    }

    let root_str = cwd
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| ".".to_string());
    let root_path = std::path::PathBuf::from(&root_str);
    let display_root = if cwd_explicit {
        root_str.clone()
    } else {
        ".".to_string()
    };

    let mut walker = Walker {
        ctx,
        root: &root_path,
        display_root: &display_root,
        with_file_types,
        exclude,
        matches: BTreeMap::new(),
        ignored: HashMap::new(),
    };
    for pattern in patterns {
        for expanded in lexe_path::expand_braces(&pattern) {
            walker.walk(&expanded)?;
        }
    }

    let array = Array::new(ctx.clone())?;
    for (index, (rel, full_path)) in walker.matches.into_iter().enumerate() {
        if with_file_types {
            let meta = std::fs::symlink_metadata(&full_path)
                .map_err(|err| crate::errors::throw_fs_error(ctx, err, "lstat", &rel))?;
            let dirent = build_glob_dirent(ctx, meta, &rel, &display_root)?;
            array.set(index, dirent)?;
        } else {
            array.set(index, rel)?;
        }
    }
    Ok(array)
}

fn build_glob_dirent<'js>(
    ctx: &Ctx<'js>,
    metadata: std::fs::Metadata,
    relative: &str,
    display_root: &str,
) -> Result<Value<'js>> {
    let p = std::path::Path::new(relative);
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative.to_string());
    let parent_rel = p
        .parent()
        .map(|par| par.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let parent_path = if p.is_absolute() {
        parent_rel
    } else if parent_rel.is_empty() {
        display_root.to_string()
    } else if display_root == "." {
        parent_rel
    } else if display_root.ends_with('/') {
        format!("{display_root}{parent_rel}")
    } else {
        format!("{display_root}/{parent_rel}")
    };

    let dirent = Class::instance(ctx.clone(), Dirent::new(metadata.file_type()))?;
    dirent.set(PredefinedAtom::Name, name)?;
    dirent.set("parentPath", parent_path)?;
    dirent.into_js(ctx)
}

pub(super) fn glob_sync<'js>(
    ctx: Ctx<'js>,
    pattern: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Array<'js>> {
    glob_collect(&ctx, pattern, options)
}

fn glob_run<'js>(
    ctx: &Ctx<'js>,
    pattern: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let array = glob_collect(ctx, pattern, options)?;
    // Node's `glob` returns an async-iterable `Glob`, so wrap the matches.
    let make: Function = ctx.eval(
        r#"(function (paths) {
  return {
    [Symbol.asyncIterator]() {
      let i = 0;
      return {
        next: () => Promise.resolve(
          i < paths.length
            ? { value: paths[i++], done: false }
            : { value: undefined, done: true }
        ),
      };
    },
  };
})"#,
    )?;
    let out: Value = make.call((array,))?;
    Ok(out)
}

fn normalize_exclude(s: &str) -> String {
    let mut path = PathBuf::new();
    for part in Path::new(s).components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir if path.file_name().is_some() => {
                path.pop();
            },
            _ => path.push(part.as_os_str()),
        }
    }
    path.to_string_lossy().into_owned()
}

struct Walker<'a, 'js> {
    ctx: &'a Ctx<'js>,
    root: &'a Path,
    display_root: &'a str,
    with_file_types: bool,
    exclude: GlobExclude<'js>,
    matches: BTreeMap<String, PathBuf>,
    ignored: HashMap<PathBuf, bool>,
}

impl<'js> Walker<'_, 'js> {
    fn excluded(&mut self, name: &Path) -> Result<bool> {
        if matches!(self.exclude, GlobExclude::None) || name.as_os_str().is_empty() {
            return Ok(false);
        }
        if let Some(&v) = self.ignored.get(name) {
            return Ok(v);
        }
        let relative = name.to_string_lossy();
        let excluded = match &self.exclude {
            GlobExclude::None => false,
            GlobExclude::Patterns(patterns) => patterns.iter().any(|p| {
                Path::new(p).is_absolute() == name.is_absolute()
                    && (lexe_path::matches_glob(&relative, p, cfg!(windows))
                        || p.strip_suffix("/**").is_some_and(|dir| {
                            lexe_path::matches_glob(&relative, dir, cfg!(windows))
                        }))
            }),
            GlobExclude::Func(callback) => {
                let item = if self.with_file_types {
                    let Ok(meta) = fs::symlink_metadata(self.root.join(name)) else {
                        return Ok(true);
                    };
                    build_glob_dirent(self.ctx, meta, &relative, self.display_root)?
                } else {
                    relative.into_owned().into_js(self.ctx)?
                };
                callback.call::<_, rquickjs::Coerced<bool>>((item,))?.0
            },
        };
        self.ignored.insert(name.to_owned(), excluded);
        Ok(excluded)
    }

    fn add(&mut self, name: &Path) -> Result<()> {
        if !self.excluded(name)? {
            let output = if name.as_os_str().is_empty() {
                ".".into()
            } else {
                name.to_string_lossy().into_owned()
            };
            self.matches.insert(output, self.root.join(name));
        }
        Ok(())
    }

    // Match one component at a time. Literal components are direct lookups,
    // and ** walks real directories without following symlink cycles. An
    // explicit component can still consume a symlink as part of the path.
    fn walk(&mut self, pattern: &str) -> Result<()> {
        let mut prefix = PathBuf::new();
        let mut parts = Vec::new();
        for part in Path::new(pattern).components() {
            match part {
                Component::CurDir => (),
                Component::ParentDir => parts.push(".."),
                Component::Normal(s) => {
                    let seg = s.to_str().unwrap();
                    if seg != "**" || parts.last() != Some(&"**") {
                        parts.push(seg);
                    }
                },
                _ => prefix.push(part.as_os_str()),
            }
        }
        let explicit = pattern.starts_with("./");
        let dirs_only = pattern.ends_with('/');
        let mut stack = vec![(prefix, 0)];
        let mut seen = HashSet::new();
        while let Some((name, pos)) = stack.pop() {
            if !seen.insert((name.clone(), pos)) {
                continue;
            }
            let path = self.root.join(&name);
            super::realpath::authorize(self.ctx, &path, false)?;
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if self.excluded(&name)? {
                continue;
            }
            let dir = meta.is_dir() || (meta.is_symlink() && path.is_dir());
            let Some(&part) = parts.get(pos) else {
                if !dirs_only || dir {
                    self.add(&name)?;
                }
                continue;
            };
            let next = parts.get(pos + 1).copied();
            if part == "**" && next.is_none() && (!dirs_only || dir) {
                self.add(&name)?;
            }
            if !dir {
                continue;
            }
            let parent = || {
                let mut parent = name.clone();
                if parent.file_name().is_some() {
                    parent.pop();
                } else if !parent.has_root() {
                    parent.push("..");
                }
                parent
            };
            if part == ".." {
                stack.push((parent(), pos + 1));
                continue;
            }
            if !part.contains(['?', '*', '[', '(']) {
                stack.push((name.join(part), pos + 1));
                continue;
            }
            if part == "**" && next.is_some() && next != Some("..") {
                stack.push((name.clone(), pos + 1));
            }
            let Ok(entries) = fs::read_dir(&path) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(base) = entry.file_name().into_string() else {
                    continue;
                };
                let child = name.join(&base);
                if part == "**" {
                    if base.starts_with('.') {
                        continue;
                    }
                    let Ok(ty) = entry.file_type() else {
                        continue;
                    };
                    if ty.is_dir() {
                        stack.push((child, pos));
                        if next == Some("..") {
                            stack.push((name.clone(), pos + 2));
                            stack.push((parent(), pos + 2));
                        }
                    } else if next.is_none() && !dirs_only {
                        self.add(&child)?;
                    } else if ty.is_symlink()
                        && (explicit
                            || next.is_some_and(|pat| {
                                lexe_path::matches_glob(&base, pat, cfg!(windows))
                            }))
                    {
                        stack.push((child, pos + 1));
                    }
                } else if lexe_path::matches_glob(&base, part, cfg!(windows)) {
                    stack.push((child, pos + 1));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    fn m(p: &str, t: &str) -> bool {
        lexe_path::matches_glob(t, p, cfg!(windows))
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
