// SPDX-License-Identifier: Apache-2.0
//! Shadow realms share a runtime, never the principal realm's hooks, CJS
//! cache, native modules or preload scripts. Stay on the ESM file path.
use rquickjs::{loader::ImportAttributes, Ctx, Error, Exception, Module, Result};
use url::Url;

pub(super) fn resolve(
    ctx: &Ctx<'_>,
    base: &str,
    name: &str,
    attr: Option<&ImportAttributes<'_>>,
) -> Result<String> {
    let url = if let Ok(url) = Url::parse(name) {
        url
    } else if name.starts_with('/') || crate::package::resolver::is_relative(name) {
        let parent = match Url::parse(base) {
            Ok(parent) => parent,
            Err(_) => Url::from_directory_path(std::env::current_dir()?)
                .map_err(|_| Exception::throw_type(ctx, "Invalid base URL"))?,
        };
        parent
            .join(name)
            .map_err(|_| Exception::throw_type(ctx, "Invalid relative URL"))?
    } else {
        return Err(Exception::throw_type(
            ctx,
            &format!("Cannot find package '{name}'"),
        ));
    };
    match url.scheme() {
        "file" | "data" => {},
        "node" => {
            return Err(Exception::throw_type(
                ctx,
                &format!("No such built-in module: {name}"),
            ))
        },
        _ => return Err(Exception::throw_type(ctx, "Unsupported module URL scheme")),
    }
    super::resolver::validate_import_attributes(ctx, url.as_str(), attr)?;
    Ok(url.to_string())
}

pub(super) fn load<'js>(ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>> {
    if name.starts_with("data:") {
        // Dispatch to the built-in data URL decoder, after the hook stage.
        return Err(Error::new_loading(name));
    }
    let path = Url::parse(name)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok())
        .ok_or_else(|| Exception::throw_type(ctx, "Invalid module URL"))?;
    if !matches!(
        path.extension().and_then(|v| v.to_str()),
        Some("js" | "mjs") | None
    ) {
        return Err(Exception::throw_type(
            ctx,
            "Unsupported ShadowRealm module format",
        ));
    }
    let file = path
        .to_str()
        .ok_or_else(|| Exception::throw_type(ctx, "Invalid module path"))?;
    lexe_utils::permissions::ensure_fs_read(ctx, file)?;
    let source = std::fs::read_to_string(path)
        .map_err(|_| Exception::throw_type(ctx, &format!("Cannot load module '{name}'")))?;
    let module = Module::declare(ctx.clone(), name, source.trim_start_matches('\u{feff}'))?;
    module.meta()?.set("url", name)?;
    Ok(module)
}
