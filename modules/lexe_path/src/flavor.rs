//! Lexical path operations for node:path. The selected flavor, not the host
//! filesystem, determines how separators, drive letters and roots are read.
use rquickjs::Result;
use std::borrow::Cow;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Flavor {
    Posix,
    Win32,
}

pub(super) const HOST: Flavor = if cfg!(windows) {
    Flavor::Win32
} else {
    Flavor::Posix
};

struct Root<'a> {
    device: Cow<'a, str>,
    absolute: bool,
    end: usize,
}

fn has_drive(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic())
}

pub(super) fn split_ext(base: &str) -> (&str, &str) {
    match base.rfind('.') {
        Some(i) if i > 0 && base != ".." => base.split_at(i),
        _ => (base, ""),
    }
}

impl Flavor {
    pub(super) fn sep(self) -> &'static str {
        if self == Self::Win32 {
            "\\"
        } else {
            "/"
        }
    }

    fn separator(self, c: char) -> bool {
        c == '/' || (self == Self::Win32 && c == '\\')
    }

    pub(super) fn absolute(self, path: &str) -> bool {
        path.starts_with(|c| self.separator(c))
            || (self == Self::Win32 && has_drive(path) && path[2..].starts_with(['/', '\\']))
    }

    fn root(self, path: &str, for_normalize: bool) -> Root<'_> {
        let absolute = self.absolute(path);
        let mut root = Root {
            device: Cow::Borrowed(""),
            absolute,
            end: usize::from(absolute),
        };
        if self == Self::Posix {
            return root;
        }
        if has_drive(path) {
            root.device = Cow::Borrowed(&path[..2]);
            root.end += 2;
        } else if absolute && path[1..].starts_with(['/', '\\']) {
            let rest = &path[2..];
            let host = rest.split(['/', '\\']).next().unwrap_or_default();
            let tail = rest[host.len()..].trim_start_matches(['/', '\\']);
            let share = tail.split(['/', '\\']).next().unwrap_or_default();
            if !host.is_empty() && for_normalize && matches!(host, "?" | ".") && !share.is_empty() {
                // Device paths can name a device directly (no implicit share).
                root.device = Cow::Owned(format!("\\\\{host}"));
                root.end = path.len() - tail.len();
            } else if !host.is_empty() && !share.is_empty() {
                if for_normalize {
                    root.device = Cow::Owned(format!("\\\\{host}\\{share}"));
                }
                let end = path.len() - tail.len() + share.len();
                root.end = (end + 1).min(path.len());
            }
        }
        root
    }

    pub(super) fn basename<'a>(self, path: &'a str, suffix: Option<&str>) -> &'a str {
        if suffix == Some(path) {
            return "";
        }
        let path = if self == Self::Win32 && has_drive(path) {
            &path[2..]
        } else {
            path
        };
        let base = path
            .trim_end_matches(|c| self.separator(c))
            .rsplit(|c| self.separator(c))
            .next()
            .unwrap_or_default();
        suffix
            .and_then(|s| base.strip_suffix(s))
            .filter(|stem| !stem.is_empty())
            .unwrap_or(base)
    }

    // Slice the original string so repeated and mixed separators survive parse/format.
    pub(super) fn parse(self, path: &str) -> (&str, &str, &str) {
        let end = self.root(path, false).end;
        let root = &path[..end];
        let tail = path[end..].trim_end_matches(|c| self.separator(c));
        if let Some(i) = tail.rfind(|c| self.separator(c)) {
            (root, &path[..end + i], &tail[i + 1..])
        } else {
            (root, root, tail)
        }
    }

    pub(super) fn dirname(self, path: &str) -> &str {
        let (_, dir, base) = self.parse(path);
        if dir.is_empty() {
            "."
        } else if self == Self::Posix && dir == "/" && !base.is_empty() && path.starts_with("//") {
            "//"
        } else {
            dir
        }
    }

    fn clean(self, tail: &str, device: &str, absolute: bool, keep_trailing: bool) -> String {
        let mut parts = Vec::new();
        for part in tail.split(|c| self.separator(c)) {
            match part {
                "" | "." => {},
                ".." if parts.last().is_some_and(|&s| s != "..") => {
                    parts.pop();
                },
                ".." if absolute => {},
                _ => parts.push(part),
            }
        }
        let mut out = String::with_capacity(device.len() + tail.len() + 2);
        out.push_str(device);
        if absolute {
            out.push_str(self.sep());
        } else if parts.is_empty() {
            out.push('.');
        } else if self == Self::Win32
            && device.is_empty()
            && (has_drive(parts[0]) || parts.iter().any(|part| part.ends_with(':')))
        {
            // A collapsed relative path must not become drive-relative.
            out.push_str(".\\");
        }
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                out.push_str(self.sep());
            }
            out.push_str(part);
        }
        if keep_trailing && !out.ends_with(self.sep()) {
            out.push_str(self.sep());
        }
        out
    }

    pub(super) fn normalize(self, path: &str) -> String {
        let root = self.root(path, true);
        self.clean(
            &path[root.end..],
            &root.device,
            root.absolute,
            path.ends_with(|c| self.separator(c)),
        )
    }

    pub(super) fn join(self, parts: &[String]) -> String {
        let mut it = parts.iter().filter(|s| !s.is_empty());
        let Some(first) = it.next() else {
            return ".".into();
        };
        let mut path = first.clone();
        for part in it {
            path.push_str(self.sep());
            path.push_str(part);
        }
        if self == Self::Win32 && self.absolute(first) && first.starts_with(['/', '\\']) {
            let head = first.len() - first.trim_start_matches(['/', '\\']).len();
            if head != 2 || head == first.len() {
                // Only the first component may explicitly introduce a UNC host.
                let trimmed = path.trim_start_matches(['/', '\\']);
                let extra = path.len() - trimmed.len() - 1;
                path.drain(..extra);
            }
        }
        self.normalize(&path)
    }

    pub(super) fn resolve(
        self,
        parts: &[String],
        cwd: impl Fn() -> Result<String>,
    ) -> Result<String> {
        let mut device = Cow::Borrowed("");
        let mut absolute = false;
        let mut segments = Vec::with_capacity(parts.len() + 1);
        for path in parts.iter().rev().filter(|p| !p.is_empty()) {
            let root = self.root(path, true);
            if !root.device.is_empty() {
                if device.is_empty() {
                    device = root.device;
                } else if !root.device.eq_ignore_ascii_case(&device) {
                    continue;
                }
            }
            if !absolute {
                segments.push(&path[root.end..]);
                absolute = root.absolute;
            }
            if absolute && (self == Self::Posix || !device.is_empty()) {
                break;
            }
        }
        let mut current;
        if !absolute || (self == Self::Win32 && device.is_empty()) {
            current = cwd()?;
            if cfg!(windows) && self == Self::Posix {
                current = current.replace('\\', "/");
                if has_drive(&current) {
                    current.drain(..2);
                }
            }
            let root = self.root(&current, true);
            if device.is_empty() {
                device = root.device;
            } else if !root.device.is_empty() && !root.device.eq_ignore_ascii_case(&device) {
                absolute = true;
            }
            if !absolute {
                segments.push(&current[root.end..]);
                absolute = root.absolute;
            }
        }
        segments.reverse();
        Ok(self.clean(&segments.join(self.sep()), &device, absolute, false))
    }

    pub(super) fn relative(
        self,
        from: String,
        to: String,
        cwd: impl Fn() -> Result<String>,
    ) -> Result<String> {
        if from == to {
            return Ok(String::new());
        }
        let from = self.resolve(&[from], &cwd)?;
        let to = self.resolve(&[to], cwd)?;
        let left: Vec<_> = from.split(self.sep()).filter(|p| !p.is_empty()).collect();
        let right: Vec<_> = to.split(self.sep()).filter(|p| !p.is_empty()).collect();
        let common = left
            .iter()
            .zip(&right)
            .take_while(|(a, b)| {
                a == b || self == Self::Win32 && a.to_lowercase() == b.to_lowercase()
            })
            .count();
        if self == Self::Win32 && common == 0 && !left.is_empty() && !right.is_empty() {
            return Ok(to);
        }
        let mut result = vec![".."; left.len() - common];
        result.extend_from_slice(&right[common..]);
        Ok(result.join(self.sep()))
    }
}
