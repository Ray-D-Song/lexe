// SPDX-License-Identifier: Apache-2.0

use std::collections::BTreeMap;

/// Shared by --env-file, process.loadEnvFile and util.parseEnv. Parse the
/// entire file before applying environment precedence so the last key wins.
pub fn parse_env_content(content: &str) -> BTreeMap<String, String> {
    let normalized;
    let mut rest = content.strip_prefix('\u{feff}').unwrap_or(content);
    if rest.contains('\r') {
        normalized = rest.replace('\r', "");
        rest = &normalized;
    }
    let mut pairs = BTreeMap::new();
    while !rest.is_empty() {
        let (line, next) = rest.split_once('\n').unwrap_or((rest, ""));
        let line_len = line.len();
        let line = line.trim_start();
        if line.starts_with('#') {
            rest = next;
            continue;
        }
        let Some((key, raw)) = line.split_once('=') else {
            rest = next;
            continue;
        };
        let key = key.trim();
        let key = key.strip_prefix("export ").unwrap_or(key).trim_start();
        if key.is_empty() {
            rest = next;
            continue;
        }
        let raw = raw.trim_start();
        let value = if let Some(quote @ ('\'' | '"' | '`')) = raw.chars().next() {
            // The first matching quote closes a value even across lines.
            // An unmatched opener consumes only its original line.
            let after = &rest[line_len - raw.len() + 1..];
            if let Some((inner, tail)) = after.split_once(quote) {
                let value = if quote == '"' {
                    inner.replace("\\n", "\n")
                } else {
                    inner.to_owned()
                };
                pairs.insert(key.to_owned(), value);
                rest = tail.split_once('\n').map_or("", |(_, next)| next);
                continue;
            }
            raw.to_owned()
        } else {
            raw.split('#')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_owned()
        };
        pairs.insert(key.to_owned(), value);
        rest = next;
    }
    pairs
}
